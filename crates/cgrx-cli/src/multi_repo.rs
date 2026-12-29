//! One MCP namespace with explicit, isolated local-worktree routing.
mod assurance;
mod bundles;
#[cfg(unix)]
mod daemon;
mod delta;
mod worker;
use super::{code_mode_bridge, managed_state_path, open_managed_runtime};
use crate::mcp_backend::RuntimeMcpBackend;
use crate::resources::{self, Limits};
use cgrx_capsule::Tokenizer;
use cgrx_code_mode::{
    DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome, advertised_tools_schema,
};
use cgrx_core::{Hash32, RepoSnapshot};
use cgrx_mcp::{
    JsonRpcError, JsonRpcRequest, JsonRpcResponse, McpMode, ResponseProfile, SHARED_MEMORY_REPO,
    Server, Toolset, model_visible_schema_json, resolve_mcp_mode, resolve_read_only,
    resolve_response_profile, resolve_toolset,
};
#[cfg(unix)]
pub(super) use daemon::{connect, daemon, doctor};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
pub(crate) use worker::{COMMAND as WORKER_COMMAND, serve as serve_worker};

fn tool_schema() -> &'static [Value] {
    static SCHEMA: OnceLock<Vec<Value>> = OnceLock::new();
    SCHEMA
        .get_or_init(|| serde_json::from_str(&model_visible_schema_json()).expect("static schema"))
}

fn is_public_tool(name: &str) -> bool {
    tool_schema().iter().any(|tool| tool["name"] == name)
}

enum EntryBackend {
    Local(Box<Server>),
    Worker(worker::Worker),
}

impl EntryBackend {
    fn dispatch(&mut self, frame: &str, skip_refresh: bool) -> io::Result<(Value, bool)> {
        match self {
            Self::Local(server) => {
                server.set_skip_refresh(skip_refresh);
                let out = server.dispatch_line(frame);
                server.set_skip_refresh(false);
                Ok((serde_json::from_str(&out)?, false))
            }
            Self::Worker(worker) if skip_refresh => {
                worker.dispatch(&format!("{}{frame}", worker::PINNED))
            }
            Self::Worker(worker) => worker.dispatch(frame),
        }
    }

    fn worker_pid(&self) -> Option<u32> {
        match self {
            Self::Local(_) => None,
            Self::Worker(worker) => Some(worker.pid()),
        }
    }
}

struct Entry {
    client: u64,
    backend: EntryBackend,
    repo_id: String,
    incarnation: String,
    accessed: u64,
    last_used: Instant,
}

// Owners share the process footprint. Recheck retention after the last open
// releases its parser, serialization and decompression buffers.
static INDEX_OPENS: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[test]
fn adaptive_budget_tracks_working_set_without_overriding_explicit_limits() {
    let mib = 1024 * 1024;
    let mut router = Router::new(1, ResponseProfile::Full, Toolset::Full);
    router.limits.adaptive = true;
    for (used, pressure, expected) in [
        (400, 1, 512),
        (910, 1, 1024),
        (1800, 1, 2048),
        (2400, 1, 2048),
        (640, 2, 1024),
        (1250, 2, 1024),
        (1250, 4, 512),
        (80, 1, 512),
    ] {
        router.adapt_memory(used * mib, pressure);
        assert_eq!(router.limits.memory_bytes, expected * mib);
    }
    router.limits.adaptive = false;
    router.limits.memory_bytes = 384 * mib;
    router.adapt_memory(910 * mib, 1);
    assert_eq!(router.limits.memory_bytes, 384 * mib);
}

#[test]
fn sibling_open_defers_memory_reclamation_until_the_last_open_finishes() {
    let mut router = Router::new(1, ResponseProfile::Full, Toolset::Full);
    router.limits.memory_bytes = 0;
    let opening = INDEX_OPENS.read().unwrap();
    assert!(router.reclaim_guard().is_none());
    drop(opening);
    assert_eq!(
        router.reclaim_guard().is_some(),
        router.footprint().is_some_and(|n| n > 0)
    );
}

struct Router {
    checkpoints_only: bool,
    last_eviction: Option<(PathBuf, &'static str, u64, Instant)>,
    last_index_open: Option<(Instant, Instant)>,
    registered: Option<PathBuf>,
    bundles: bundles::Bundles,
    client: u64,
    transport: Server,
    entries: BTreeMap<PathBuf, Entry>,
    recall_reader: Option<(PathBuf, Vec<u8>, worker::Worker, Instant)>,
    max_repos: usize,
    response_profile: ResponseProfile,
    toolset: Toolset,
    mode: McpMode,
    read_only: bool,
    workflow_store: Option<PathBuf>,
    skip_refresh_next: bool,
    clock: u64,
    nonce: String,
    limits: Limits,
    reclaimed: u64,
    model_releases: u64,
    response_repo: Option<String>,
}

pub(super) fn serve(args: &[String]) -> Result<(), String> {
    let mut router = configured(args, false)?;
    serve_stdio(&mut router)
}

fn configured(args: &[String], shared: bool) -> Result<Router, String> {
    let mut max_repos = if shared { 2 } else { 1 };
    let mut limits = Limits {
        adaptive: cfg!(any(target_os = "linux", target_os = "macos")),
        ..Limits::default()
    };
    if shared {
        limits.idle = Duration::from_secs(3600);
        limits.memory_bytes = 2 * 1024 * 1024 * 1024;
    }
    let mut response_profile_arg = None;
    let mut toolset_arg = None;
    let mut mode_arg = None;
    let mut read_only_flag = false;
    let mut workflow_store = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--multi-repo" => {}
            "--read-only" => {
                read_only_flag = true;
            }
            "--mode" => {
                i += 1;
                mode_arg = Some(
                    args.get(i)
                        .ok_or("--mode requires code or classic")?
                        .as_str(),
                );
            }
            "--store" => {
                i += 1;
                let path = PathBuf::from(args.get(i).ok_or("--store requires an absolute path")?);
                if !path.is_absolute() {
                    return Err("--store requires an absolute directory path".to_owned());
                }
                workflow_store = Some(path);
            }
            "--max-repos" => {
                i += 1;
                max_repos = args
                    .get(i)
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| (1..=16).contains(n))
                    .ok_or("--max-repos requires an integer from 1 to 16")?;
            }
            "--toolset" => {
                i += 1;
                toolset_arg = Some(
                    args.get(i)
                        .ok_or("--toolset requires minimal, standard or full")?
                        .as_str(),
                );
            }
            "--response-profile" => {
                i += 1;
                response_profile_arg = Some(
                    args.get(i)
                        .ok_or(
                            "--response-profile requires full, token-efficient or structured-only",
                        )?
                        .as_str(),
                );
            }
            "--idle-seconds" | "--resource-wait-seconds" => {
                let option = &args[i];
                i += 1;
                let seconds = args.get(i).and_then(|s| s.parse::<f64>().ok())
                    .filter(|s| s.is_finite() && *s >= if option == "--idle-seconds" { 0.01 } else { 0.0 } && *s <= 86400.0)
                    .ok_or("resource timeout must be finite and nonnegative; idle must be at least0.01 seconds")?;
                let value = Duration::from_secs_f64(seconds);
                if option == "--idle-seconds" {
                    limits.idle = value;
                } else {
                    limits.wait = value;
                }
            }
            "--memory-budget-mib" => {
                limits.adaptive = false;
                i += 1;
                limits.memory_bytes = args
                    .get(i)
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| (1..=65536).contains(n))
                    .ok_or("--memory-budget-mib requires1..65536")?
                    * 1024
                    * 1024;
            }
            "--max-active-requests" => {
                i += 1;
                limits.active = args
                    .get(i)
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| (1..=16).contains(n))
                    .ok_or("--max-active-requests requires1..16")?;
            }
            _ => {
                return Err(
                    "unsupported multi-repo option; root/state/watch-root are mutually exclusive"
                        .to_owned(),
                );
            }
        }
        i += 1;
    }
    let mode = resolve_mcp_mode(std::env::var("CGRX_MCP_MODE").ok().as_deref(), mode_arg);
    let read_only = resolve_read_only(
        std::env::var("CGRX_READ_ONLY").ok().as_deref(),
        read_only_flag,
    );
    let explicit_profile = std::env::var("CGRX_RESPONSE_PROFILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some()
        || response_profile_arg.is_some();
    let response_profile = if mode == McpMode::Code && !explicit_profile {
        ResponseProfile::Full
    } else {
        resolve_response_profile(
            std::env::var("CGRX_RESPONSE_PROFILE").ok().as_deref(),
            response_profile_arg,
        )
    };
    let toolset = resolve_toolset(std::env::var("CGRX_TOOLSET").ok().as_deref(), toolset_arg);
    let mut router = Router::new(max_repos, response_profile, toolset);
    router.mode = mode;
    router.read_only = read_only;
    router.workflow_store = workflow_store;
    router.limits = limits;
    cgrx_store::configure_memory_model_worker(std::env::current_exe().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    Ok(router)
}

fn idle_wait(router: &Router) -> Option<Duration> {
    let mut timeout = router
        .entries
        .values()
        .map(|entry| {
            let idle = router.limits.idle.saturating_sub(entry.last_used.elapsed());
            if let EntryBackend::Local(server) = &entry.backend {
                idle.min(server.maintenance_wait().unwrap_or(idle))
            } else {
                idle
            }
        })
        .min();
    if let Some((_, _, _, last_used)) = &router.recall_reader {
        let recall_timeout = router.limits.idle.saturating_sub(last_used.elapsed());
        timeout = Some(timeout.map_or(recall_timeout, |current| current.min(recall_timeout)));
    }
    timeout
}

fn maintain(router: &mut Router) {
    router.reap_idle();
    for entry in router.entries.values_mut() {
        if let EntryBackend::Local(server) = &mut entry.backend {
            server.maintain();
        }
    }
    router.reclaim_over_budget();
}

fn serve_stdio(router: &mut Router) -> Result<(), String> {
    let mut code_mode = if router.mode == McpMode::Code {
        let tools = router.classic_tools_schema();
        let cfg = router.dispatcher_config();
        Some(code_mode_bridge::LazyCodeModeSession::new(cfg, tools)?)
    } else {
        None
    };

    struct RouterDispatcher<'a> {
        router: &'a mut Router,
        config: DispatcherConfig,
        next_id: u64,
    }
    impl ToolDispatcher for RouterDispatcher<'_> {
        fn last_index_open(&self) -> Option<(Instant, Instant)> {
            self.router.last_index_open
        }
        fn config(&self) -> &DispatcherConfig {
            &self.config
        }
        fn call_underlying_tool(
            &mut self,
            name: &str,
            arguments: Value,
            skip_refresh: bool,
        ) -> Result<ToolOutcome, ToolError> {
            self.next_id += 1;
            let frame = json!({
                "jsonrpc": "2.0",
                "id": self.next_id,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            });
            let reply = self
                .router
                .dispatch_with_pin(&frame.to_string(), skip_refresh);
            code_mode_bridge::parse_classic_tool_response(&reply)
        }
    }

    let receive = read_stdio_frames();
    let mut stdout = io::stdout().lock();
    loop {
        router.reap_idle();
        let line = match recv_stdio_frame(&receive, idle_wait(router)) {
            Ok(Ok(line)) => line,
            Ok(Err(error)) => {
                // One junk frame must not kill the session: answer a parse
                // error and resync at the next frame boundary.
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {"code": -32700, "message": error},
                });
                writeln!(stdout, "{response}").map_err(|e| e.to_string())?;
                stdout.flush().map_err(|e| e.to_string())?;
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {
                maintain(router);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = if let Some(session) = code_mode.as_mut() {
            let mut dispatcher = RouterDispatcher {
                router,
                config: session.config().clone(),
                next_id: 0,
            };
            code_mode_bridge::dispatch_code_mode_line(
                &line,
                session,
                &mut dispatcher,
                |disp, raw| disp.router.dispatch(raw),
            )
        } else {
            router.dispatch(&line)
        };
        if !response.is_empty() {
            writeln!(stdout, "{response}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
            router.complete_response();
        }
    }
    Ok(())
}

// A bounded reader permits the dispatcher to maintain its own graph while idle.
pub(super) fn read_stdio_frames() -> mpsc::Receiver<Result<String, String>> {
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let stdin = io::stdin();
        read_frames(stdin.lock(), |frame| send.send(frame).is_ok());
    });
    receive
}

fn read_frames(mut input: impl BufRead, mut accept: impl FnMut(Result<String, String>) -> bool) {
    loop {
        let mut line = Vec::new();
        let result = (&mut input)
            .take(16 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut line);
        let mut terminal = false;
        let frame = match result {
            Ok(0) => return,
            Ok(_) if line.len() > 16 * 1024 * 1024 && !line.ends_with(b"\n") => {
                // The take() limit stopped mid-line: drain the remainder
                // so the next read resyncs at a frame boundary, then
                // report the oversize frame without ending the session.
                if input.skip_until(b'\n').is_err() {
                    return;
                }
                Err("MCP frame exceeds 16MiB".to_owned())
            }
            Ok(_) if line.len() > 16 * 1024 * 1024 => Err("MCP frame exceeds 16MiB".to_owned()),
            Ok(_) => String::from_utf8(line).map_err(|_| "MCP frame must be UTF-8".to_owned()),
            Err(error) => {
                terminal = true;
                Err(error.to_string())
            }
        };
        if !accept(frame) || terminal {
            return;
        }
    }
}

pub(super) fn recv_stdio_frame(
    receive: &mpsc::Receiver<Result<String, String>>,
    timeout: Option<Duration>,
) -> Result<Result<String, String>, RecvTimeoutError> {
    match timeout {
        Some(timeout) => receive.recv_timeout(timeout),
        None => receive.recv().map_err(|_| RecvTimeoutError::Disconnected),
    }
}

impl Router {
    fn new(max_repos: usize, response_profile: ResponseProfile, toolset: Toolset) -> Self {
        Self {
            last_eviction: None,
            checkpoints_only: false,
            registered: None,
            bundles: bundles::Bundles::configured(toolset),
            client: 0,
            transport: Server::new(RepoSnapshot {
                repo_revision: String::new(),
                working_tree_digest: Hash32([0; 32]),
                graph_generation: 0,
            })
            .with_response_profile(response_profile)
            .with_toolset(toolset),
            last_index_open: None,
            entries: BTreeMap::new(),
            recall_reader: None,
            max_repos,
            response_profile,
            toolset,
            mode: McpMode::Code,
            read_only: false,
            workflow_store: None,
            skip_refresh_next: false,
            clock: 0,
            nonce: format!(
                "{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ),
            limits: Limits::default(),
            reclaimed: 0,
            model_releases: 0,
            response_repo: None,
        }
    }

    fn complete_response(&mut self) {
        if let Some(repo) = self.response_repo.take()
            && let Some(entry) = self
                .entries
                .values_mut()
                .find(|entry| entry.repo_id == repo)
        {
            // Includes execution, response decoration and a slow stdout reader.
            entry.last_used = Instant::now();
        }
    }

    fn reap_idle(&mut self) {
        if self
            .recall_reader
            .as_ref()
            .is_some_and(|(_, _, _, last_used)| last_used.elapsed() >= self.limits.idle)
        {
            self.recall_reader = None;
        }
        let before = self.entries.len();
        self.entries.retain(|root, entry| {
            if entry.last_used.elapsed() < self.limits.idle {
                return true;
            }
            self.last_eviction = Some((root.clone(), "idle", 0, Instant::now()));
            false
        });
        if self.entries.len() < before {
            self.reclaimed += (before - self.entries.len()) as u64;
            if self.entries.is_empty() {
                self.model_releases += u64::from(cgrx_store::release_memory_model());
            }
            resources::relieve();
        }
    }

    fn footprint(&self) -> Option<u64> {
        let parent = resources::footprint_for(std::process::id())?;
        Some(worker::owners().keys().fold(parent, |total, &pid| {
            total.saturating_add(resources::footprint_for(pid).unwrap_or(0))
        }))
    }

    fn adapt_memory(&mut self, used: u64, pressure: i32) {
        if self.limits.adaptive {
            const FLOOR: u64 = 512 * 1024 * 1024;
            // macOS warning and critical pressure have different retention costs.
            let ceiling = match pressure {
                2 => 2 * FLOOR,
                3.. => FLOOR,
                _ => 4 * FLOOR,
            };
            self.limits.memory_bytes = used.clamp(FLOOR, ceiling).next_power_of_two();
        }
    }

    fn reclaim_guard(&mut self) -> Option<std::sync::RwLockWriteGuard<'static, ()>> {
        let used = self.footprint()?;
        #[cfg(unix)]
        if self.limits.adaptive {
            self.adapt_memory(used, daemon::memory_pressure());
        }
        if used <= self.limits.memory_bytes {
            return None;
        }
        match INDEX_OPENS.try_write() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(err)) => Some(err.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    fn reclaim_over_budget(&mut self) {
        let Some(_guard) = self.reclaim_guard() else {
            return;
        };
        self.recall_reader = None;
        self.model_releases += u64::from(cgrx_store::release_memory_model());
        resources::relieve();
        // Reclaim speculative work before dropping a verified graph.
        let mut dead_workers = Vec::new();
        for (repo_id, entry) in &mut self.entries {
            match &mut entry.backend {
                EntryBackend::Worker(worker) => {
                    if worker.relieve().is_err() {
                        dead_workers.push(repo_id.clone());
                    }
                }
                EntryBackend::Local(server) => server.relieve_backend_memory(),
            }
        }
        // A worker that no longer answers is removed now, not retained until
        // its (near-zero) footprint happens to trigger eviction later.
        for repo_id in dead_workers {
            if self.entries.remove(&repo_id).is_some() {
                self.reclaimed += 1;
            }
        }
        resources::relieve();
        while self
            .footprint()
            .is_some_and(|bytes| bytes > self.limits.memory_bytes)
        {
            // Only the owner of the globally oldest worker may evict it.
            // Snapshot readers are accounted for but have no graph to evict.
            let victim = if self.registered.is_some() {
                let pid = worker::owners()
                    .iter()
                    .filter_map(|(&pid, t)| t.map(|time| (time, pid)))
                    .min()
                    .map(|(_, pid)| pid);
                self.entries
                    .iter()
                    .find(|(_, e)| e.backend.worker_pid() == pid)
            } else {
                self.entries.iter().min_by_key(|(_, e)| e.accessed)
            };
            let Some((oldest, entry)) = victim else {
                break;
            };
            let oldest = oldest.clone();
            let pid = entry.backend.worker_pid();
            self.last_eviction = Some((
                oldest.clone(),
                "memory_budget",
                pid.and_then(resources::footprint_for).unwrap_or(0),
                Instant::now(),
            ));
            self.entries.remove(&oldest);
            self.reclaimed += 1;
            resources::relieve();
        }
    }

    fn dispatcher_config(&self) -> DispatcherConfig {
        DispatcherConfig {
            toolset: self.toolset,
            read_only: self.read_only,
            multi_repo: true,
            default_repo: None,
            workflow_store: self.workflow_store.clone(),
        }
    }

    fn classic_tools_schema(&self) -> Vec<Value> {
        let mut schema: Vec<_> = tool_schema()
            .iter()
            .filter(|tool| self.transport.allows_tool(tool["name"].as_str().unwrap()))
            .cloned()
            .collect();
        schema.extend(self.bundles.schemas.iter().cloned());
        if assurance::enabled(self.toolset) {
            schema.extend(assurance::schemas());
        }
        for tool in &mut schema {
            if tool["inputSchema"]["properties"].get("repo").is_none() {
                tool["inputSchema"]["properties"]["repo"] = json!({"type":"string","description":"Absolute local Git worktree root. Required on every call."});
            }
            let s = &mut tool["inputSchema"];
            if s.get("required").is_none() {
                s["required"] = json!([]);
            }
            let required = s["required"].as_array_mut().unwrap();
            if !required.contains(&json!("repo")) {
                required.push(json!("repo"));
            }
        }
        schema
    }

    fn dispatch_with_pin(&mut self, line: &str, skip_refresh: bool) -> String {
        self.skip_refresh_next = skip_refresh;
        let out = self.dispatch(line);
        self.skip_refresh_next = false;
        out
    }

    fn dispatch(&mut self, line: &str) -> String {
        let started = Instant::now();
        self.last_index_open = None;
        self.response_repo = None;
        let Ok(mut request) = serde_json::from_str::<JsonRpcRequest>(line) else {
            return self.transport.dispatch_line(line);
        };
        if request.id.is_none() || request.jsonrpc != "2.0" {
            return self.transport.dispatch_line(line);
        }
        if request.method == "ping" {
            return serde_json::to_string(&JsonRpcResponse::success(
                request.id.unwrap(),
                json!({}),
            ))
            .expect("ping response");
        }
        if request.method == "tools/list" {
            let schema = self.classic_tools_schema();
            return serde_json::to_string(&JsonRpcResponse::success(
                request.id.unwrap(),
                json!({"tools":schema}),
            ))
            .expect("response");
        }
        if request.method != "tools/call" {
            return self.transport.dispatch_line(line);
        }
        let name = request.params["name"].as_str().unwrap_or("").to_owned();
        let projection = delta::take(&mut request.params);
        let brief_status = name == "status" && request.params["arguments"]["brief"] == true;
        let mut repo_id = None;
        let mut cache = "none";
        let id = request.id.clone().unwrap();
        // Reject invalid memory input without loading a graph, queuing behind
        // inference work, or starting any repository mutation.
        let bundle = self.bundles.contains(&name);
        let quality = assurance::enabled(self.toolset) && assurance::NAMES.contains(&name.as_str());
        let validation = if quality {
            assurance::validate(&name, &request.params["arguments"])
        } else if bundle {
            self.bundles.validate(&name, &request.params["arguments"])
        } else if !is_public_tool(&name) || !self.transport.allows_tool(&name) {
            Err(error("cgrx.tool_not_found", "unknown or disabled tool"))
        } else {
            cgrx_mcp::validate_memory_arguments(&name, &request.params["arguments"])
        };
        let admission = Instant::now();
        let permit = validation
            .as_ref()
            .ok()
            .map(|_| resources::acquire(&self.limits));
        let admission_us = admission.elapsed().as_micros();
        let result = validation.and_then(|_| {
            permit
                .as_ref()
                .expect("validated request")
                .as_ref()
                .map_err(|failure| {
                    let mut error = if failure.kind() == io::ErrorKind::WouldBlock {
                        JsonRpcError::typed(
                            -32020,
                            "cgrx.resource_busy",
                            "active request budget exhausted; request was not started",
                        )
                    } else {
                        JsonRpcError::typed(
                            -32020,
                            "cgrx.resource_unavailable",
                            "resource admission unavailable; request was not started",
                        )
                    };
                    if let Some(data) = error.data.as_mut() {
                        data["request_started"] = json!(false);
                    }
                    error
                })
                .and_then(|_| {
                    if quality {
                        self.assess(request, &mut repo_id, &mut cache)
                    } else if bundle {
                        self.bundle(request, &mut repo_id, &mut cache)
                    } else if request.params["arguments"]["repo"] == SHARED_MEMORY_REPO {
                        serde_json::from_str(&self.transport.dispatch_line(line))
                            .map_err(|_| error("cgrx.internal", "invalid shared memory response"))
                    } else {
                        self.call(request, &mut repo_id, &mut cache, true)
                    }
                })
        });
        let mut value = result.unwrap_or_else(|e| {
            serde_json::to_value(JsonRpcResponse::error(id, e)).expect("error response")
        });
        // Reuse one inference child throughout a tool call, including memory
        // backfill batches; reap it only after durable-write verification.
        self.model_releases += u64::from(cgrx_store::release_memory_model());
        let reclaim = Instant::now();
        self.reclaim_over_budget();
        let reclaim_us = reclaim.elapsed().as_micros();
        if name == "status"
            && let Some(result) = value.get_mut("result")
        {
            let control = (!brief_status || self.response_profile == ResponseProfile::Full).then(|| json!({"idle_seconds":self.limits.idle.as_secs_f64(),"memory_budget_bytes":self.limits.memory_bytes,
                "adaptive_memory":self.limits.adaptive,"max_active_requests":self.limits.active,"max_repos":self.max_repos,"retained_repos":self.entries.len(),
                "reclaimed_repos":self.reclaimed,"model_releases":self.model_releases,"process_footprint_bytes":self.footprint(),
                "runtime_worker_repos": self.entries.values().filter(|entry| entry.backend.worker_pid().is_some()).count(),
                "embedding_lifetime":"request-scoped native worker",
                "memory_budget_kind":"post-request soft retention; active allocations are not interrupted"}));
            if let Some(structured) = result.get_mut("structuredContent") {
                add_status_resources(structured, control.as_ref());
            }
            if let Some(content) = result["content"].as_array_mut() {
                for item in content {
                    if item["type"] == "text"
                        && let Some(text) = item["text"].as_str()
                        && let Ok(mut compact) = serde_json::from_str::<Value>(text)
                    {
                        add_status_resources(
                            &mut compact,
                            control.as_ref().filter(|_| !brief_status),
                        );
                        item["text"] = json!(compact.to_string());
                    }
                }
            }
        }
        if let Some(projection) = projection {
            projection.apply(&mut value);
        }
        let text = value.to_string();
        self.response_repo = repo_id.clone();
        record_usage(
            &name,
            repo_id.as_deref(),
            cache,
            &value,
            started,
            (line.len(), text.len()),
            [
                admission_us,
                self.last_index_open
                    .map_or(0, |(a, b)| b.duration_since(a).as_micros()),
                reclaim_us,
            ],
        );
        drop(permit);
        text
    }

    fn call(
        &mut self,
        request: JsonRpcRequest,
        repo_id: &mut Option<String>,
        cache: &mut &'static str,
        recover: bool,
    ) -> Result<Value, JsonRpcError> {
        let name = request.params["name"].as_str().unwrap_or("");
        let mut args = request.params["arguments"]
            .as_object()
            .cloned()
            .ok_or_else(|| error("cgrx.invalid_arguments", "arguments must be an object"))?;
        let repo = args
            .remove("repo")
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or_else(|| {
                error(
                    "cgrx.invalid_repository",
                    "repo must be an absolute Git worktree root",
                )
            })?;
        let p = Path::new(&repo);
        if !p.is_absolute() {
            return Err(error("cgrx.invalid_repository", "repo must be absolute"));
        }
        let root = p
            .canonicalize()
            .ok()
            .filter(|p| p.is_dir())
            .ok_or_else(|| {
                error(
                    "cgrx.invalid_repository",
                    "repository directory does not exist",
                )
            })?;
        if name == "memory_record_batch" {
            args.insert("repo".to_owned(), json!(root));
        }
        let identity = blake3::hash(root.as_os_str().as_encoded_bytes())
            .to_hex()
            .to_string();
        *repo_id = Some(identity.clone());
        self.clock = self
            .clock
            .checked_add(1)
            .ok_or_else(|| error("cgrx.repository_unavailable", "session counter exhausted"))?;
        if self.checkpoints_only && working_checkpoint(&request.params) {
            validate_root(&root)?;
            // Generation zero is a revision-only snapshot. No graph or code
            // evidence is claimed for a task-scoped working checkpoint.
            let snapshot = cgrx_cli::MemorySnapshotReader::checkpoint(&root)
                .map_err(|_| error("cgrx.repository_unavailable", "cannot pin checkpoint HEAD"))?;
            return self.memory_call(&root, &identity, request.id, name, args, snapshot);
        }
        if !self.entries.contains_key(&root) {
            validate_root(&root)?;
            // Open before eviction: a failed load must not destroy usable entries.
            let state = managed_state_path(&root).map_err(|_| {
                error(
                    "cgrx.repository_unavailable",
                    "managed index path unavailable",
                )
            })?;
            if checkpoint(&request.params) {
                match fs::symlink_metadata(state.join(".cgrx/CURRENT")) {
                    Ok(_) => match self.memory_snapshot(&root, &state) {
                        Some(Some(snapshot)) => {
                            return self
                                .memory_call(&root, &identity, request.id, name, args, snapshot);
                        }
                        Some(None) => {
                            // A verified publication predates HEAD. Memory checks
                            // provenance against live files and the current revision.
                        }
                        None => {
                            return Err(error(
                                "cgrx.repository_unavailable",
                                "cannot verify the memory snapshot",
                            ));
                        }
                    },
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        self.recall_reader = None;
                    }
                    Err(_) => {
                        return Err(error(
                            "cgrx.repository_unavailable",
                            "cannot inspect the memory snapshot",
                        ));
                    }
                }
                let snapshot = cgrx_cli::MemorySnapshotReader::checkpoint(&root)
                    .map_err(|_| error("cgrx.repository_unavailable", "cannot pin memory HEAD"))?;
                return self.memory_call(&root, &identity, request.id, name, args, snapshot);
            }
            self.recall_reader = None;
            *cache = "miss";
            let _open = INDEX_OPENS.read().unwrap_or_else(|err| err.into_inner());
            let opening = Instant::now();
            let backend = if self.registered.is_some()
                || (self.max_repos == 1 && worker::preferred(&state, self.limits.memory_bytes))
            {
                worker::Worker::start(
                    &root,
                    &state,
                    self.toolset,
                    self.response_profile,
                    self.registered.as_ref() == Some(&root),
                )
                .map(EntryBackend::Worker)
            } else {
                open_managed_runtime(&root, &state).map(|runtime| {
                    let mut server = Server::with_backend(RuntimeMcpBackend::managed(
                        runtime,
                        root.clone(),
                        state,
                    ))
                    .with_response_profile(self.response_profile)
                    .with_toolset(self.toolset);
                    server.attach_memory_store(&root);
                    EntryBackend::Local(Box::new(server))
                })
            };
            self.last_index_open = Some((opening, Instant::now()));
            let backend = backend.map_err(|detail| {
                if detail.starts_with("store_busy:") {
                    return error(
                        "cgrx.store_busy",
                        "another process is publishing this index; retry after it finishes",
                    );
                }
                error(
                    "cgrx.repository_unavailable",
                    "repository indexing failed; check Git HEAD and source readability",
                )
            })?;
            if self.entries.len() >= self.max_repos {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(path, e)| (Some(*path) == self.registered.as_ref(), e.accessed))
                    .map(|(p, _)| p.clone())
                    .expect("nonempty cache");
                if self.registered.as_ref() == Some(&oldest) {
                    self.last_eviction = Some((oldest.clone(), "capacity", 0, Instant::now()));
                }
                self.entries.remove(&oldest);
                self.reclaimed += 1;
                resources::relieve();
                *cache = "eviction";
            }
            self.entries.insert(
                root.clone(),
                Entry {
                    client: self.client,
                    backend,
                    repo_id: identity,
                    incarnation: format!("{}-{}", self.nonce, self.clock),
                    accessed: self.clock,
                    last_used: Instant::now(),
                },
            );
        } else {
            *cache = "hit";
        }
        let entry = self.entries.get_mut(&root).expect("entry loaded");
        entry.client = self.client;
        entry.accessed = self.clock;
        if self.client != 0
            && let Some(pid) = entry.backend.worker_pid()
        {
            worker::owners().insert(pid, Some(Instant::now()));
        }
        if name == "expand" {
            let handle = args
                .get("handle")
                .and_then(Value::as_str)
                .ok_or_else(|| error("cgrx.invalid_arguments", "handle must be a string"))?;
            let inner = entry.unwrap_handle(handle)?;
            args.insert("handle".to_owned(), json!(inner));
        }
        let frame = json!({"jsonrpc":"2.0","id":request.id,"method":"tools/call","params":{"name":name,"arguments":args}});
        let skip_refresh = self.skip_refresh_next;
        self.skip_refresh_next = false;
        let (mut response, released) = match entry
            .backend
            .dispatch(&frame.to_string(), skip_refresh)
        {
            Ok(reply) => reply,
            Err(_) => {
                // A request may have reached the worker. Never replay a mutation.
                let retry = recover && name == "status" && entry.backend.worker_pid().is_some();
                self.entries.remove(&root);
                self.reclaimed += 1;
                resources::relieve();
                if retry {
                    let result = self.call(request, repo_id, cache, false);
                    if result.is_ok() {
                        *cache = "reopened";
                    }
                    return result;
                }
                if matches!(
                    name,
                    "memory_record" | "memory_record_batch" | "memory_update" | "memory_forget"
                ) {
                    return Err(JsonRpcError::typed(
                        -32020,
                        "cgrx.memory_write_uncertain",
                        "Lost worker reply. Check stored facts and versions before retrying. No automatic replay.",
                    ));
                }
                return Err(error(
                    "cgrx.repository_unavailable",
                    "repository backend exited or broke its response",
                ));
            }
        };
        self.model_releases += u64::from(released);
        if matches!(
            name,
            "prepare_task_context"
                | "prepare_change_plan"
                | "prepare_edit_bundle"
                | "diagnose_failure"
                | "prepare_fix"
                | "find_implementation_examples"
        ) && let Some(result) = response.get_mut("result")
            && let Some(packet) = result.get_mut("structuredContent")
        {
            decorate(packet, &root, &entry.repo_id, Some(entry));
            let budget = request.params["arguments"]["budget"]
                .as_u64()
                .and_then(|b| u32::try_from(b).ok());
            cgrx_mcp::bound_task_context(packet, budget)?;
            if self.response_profile == ResponseProfile::TokenEfficient
                && (packet.get("context_cache").is_some() || packet.get("replacements").is_some())
            {
                // Keep the worktree digest even for a short revision tag. The same
                // graph generation can serve several different uncommitted edits.
                let revision = packet["snapshot"]["repo_revision"]
                    .as_str()
                    .unwrap_or_default();
                let tag = format!(
                    "{}@{}",
                    revision.chars().take(12).collect::<String>(),
                    packet["snapshot"]["graph_generation"]
                );
                packet["at"] = json!(tag);
                packet["working_tree_digest"] = packet["snapshot"]["working_tree_digest"].take();
                if let Some(fields) = packet.as_object_mut() {
                    fields.remove("snapshot");
                    fields.remove("repo_id");
                    fields.retain(|name, v| {
                        name == "definitions" || !v.as_array().is_some_and(Vec::is_empty)
                    });
                }
            }
            let text = packet.to_string();
            if let Some(item) = result["content"]
                .as_array_mut()
                .and_then(|items| items.first_mut())
                && item["type"] == "text"
            {
                item["text"] = json!(text);
            }
        } else {
            decorate_response(&mut response, &root, &entry.repo_id, Some(entry));
        }
        Ok(response)
    }

    fn memory_call(
        &self,
        root: &Path,
        identity: &str,
        id: Option<Value>,
        name: &str,
        args: serde_json::Map<String, Value>,
        snapshot: RepoSnapshot,
    ) -> Result<Value, JsonRpcError> {
        let mut server = Server::new(snapshot)
            .with_toolset(self.toolset)
            .with_response_profile(self.response_profile);
        server.attach_memory_store(root);
        let frame = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
        let mut reply = serde_json::from_str(&server.dispatch_line(&frame.to_string()))
            .map_err(|_| error("cgrx.internal", "invalid memory response"))?;
        decorate_response(&mut reply, root, identity, None);
        Ok(reply)
    }

    // A null reply means the verified publication predates the current HEAD.
    fn memory_snapshot(&mut self, root: &Path, state: &Path) -> Option<Option<RepoSnapshot>> {
        let mut pointer = Vec::new();
        fs::File::open(state.join(".cgrx/CURRENT"))
            .ok()?
            .take(18)
            .read_to_end(&mut pointer)
            .ok()?;
        if pointer.len() != 17 {
            return None;
        }
        if self
            .recall_reader
            .as_ref()
            .is_none_or(|(path, current, _, _)| path != root || *current != pointer)
        {
            self.recall_reader = None;
            let worker =
                worker::Worker::start_snapshot(root, state, self.toolset, self.response_profile)
                    .ok()?;
            self.recall_reader = Some((root.to_path_buf(), pointer, worker, Instant::now()));
        }
        let (_, _, worker, last_used) = self.recall_reader.as_mut()?;
        let Ok((snapshot, _)) = worker.dispatch(worker::SNAPSHOT) else {
            self.recall_reader = None;
            return None;
        };
        *last_used = Instant::now();
        serde_json::from_value(snapshot).ok()
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        self.entries.clear();
        cgrx_store::release_memory_model();
        resources::relieve();
    }
}

fn add_status_resources(value: &mut Value, control: Option<&Value>) {
    if let Some(control) = control {
        value["resource_control"] = control.clone();
    }
    if let Some(server) = value.get_mut("server").and_then(Value::as_object_mut) {
        server.insert("pid".to_owned(), json!(std::process::id()));
    }
}

fn refresh_payload_tokens(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if object.remove("payload_tokens").is_none() {
        return;
    }
    let encoded = serde_json::to_string(value).expect("decorated compact result serializes");
    let tokens = Tokenizer::o200k_base()
        .expect("bundled o200k tokenizer")
        .count(&encoded);
    value["payload_tokens"] = json!(tokens);
}

impl Entry {
    fn session(&self) -> String {
        if self.client == 0 {
            self.incarnation.clone()
        } else {
            format!("{}-{}", self.incarnation, self.client)
        }
    }
    fn wrap_handle(&self, inner: &str) -> String {
        format!("cgrxm1:{}", json!([self.repo_id, self.session(), inner]))
    }
    fn unwrap_handle(&self, public: &str) -> Result<String, JsonRpcError> {
        let fail = || {
            error(
                "cgrx.handle_not_found",
                "handle belongs to another repository or expired session; run orient again",
            )
        };
        let envelope: [String; 3] =
            serde_json::from_str(public.strip_prefix("cgrxm1:").ok_or_else(fail)?)
                .map_err(|_| fail())?;
        if envelope[0] != self.repo_id || envelope[1] != self.session() {
            return Err(fail());
        }
        Ok(envelope[2].clone())
    }
}

fn checkpoint(params: &Value) -> bool {
    let args = &params["arguments"];
    if args["repo"] == SHARED_MEMORY_REPO {
        return false;
    }
    let unbound = |record: &Value| {
        record.is_object() && record["symbol"].is_null() && record["symbol_ref"].is_null()
    };
    match params["name"].as_str() {
        Some("memory_recall") => args.get("include_code").is_none_or(|v| v == false),
        Some("memory_record") => unbound(args),
        Some("memory_record_batch") => args["records"]
            .as_array()
            .is_some_and(|records| records.iter().all(unbound)),
        Some("memory_update") => unbound(&args["record"]),
        Some("memory_forget") => true,
        _ => false,
    }
}

fn working_checkpoint(params: &Value) -> bool {
    let args = &params["arguments"];
    if args["repo"] == SHARED_MEMORY_REPO {
        return false;
    }
    let record = match params["name"].as_str() {
        Some("memory_recall") => {
            return args["task_id"].is_string()
                && args["memory_kind"] == "working"
                && args["include_code"] == false
                && args.get("query").is_none()
                && args.get("id").is_none()
                && args["include_history"] != true;
        }
        Some("memory_record") => args,
        Some("memory_update") => &args["record"],
        _ => return false,
    };
    record["memory_kind"] == "working"
        && record["task_id"].is_string()
        && record["source_kind"] != "code"
        && ["symbol", "symbol_ref", "path", "span"]
            .iter()
            .all(|k| record.get(k).is_none())
}

fn decorate_response(response: &mut Value, root: &Path, identity: &str, entry: Option<&Entry>) {
    // Only public continuation fields are rewritten, never sealed RCC/QBEC data.
    if let Some(result) = response.get_mut("result") {
        if let Some(structured) = result.get_mut("structuredContent") {
            decorate(structured, root, identity, entry);
            if structured.get("payload_tokens").is_some() {
                refresh_payload_tokens(structured);
            }
        }
        if let Some(content) = result["content"].as_array_mut() {
            for item in content {
                if item["type"] == "text"
                    && let Some(text) = item["text"].as_str()
                    && let Ok(mut compact) = serde_json::from_str::<Value>(text)
                {
                    decorate(&mut compact, root, identity, entry);
                    refresh_payload_tokens(&mut compact);
                    item["text"] = json!(compact.to_string());
                }
            }
        }
    }
}

fn decorate(value: &mut Value, root: &Path, identity: &str, entry: Option<&Entry>) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    obj.insert("repo".to_owned(), json!(root));
    obj.insert("repo_id".to_owned(), json!(identity));
    let Some(entry) = entry else { return };
    for field in ["next_handles", "next"] {
        if let Some(handles) = obj.get_mut(field).and_then(Value::as_array_mut) {
            for handle in handles {
                if let Some(s) = handle.as_str() {
                    *handle = json!(entry.wrap_handle(s));
                }
            }
        }
    }
    if let Some(handle) = obj.get_mut("handle")
        && let Some(s) = handle.as_str()
    {
        *handle = json!(entry.wrap_handle(s));
    }
}

fn validate_root(root: &Path) -> Result<(), JsonRpcError> {
    let output = Command::new(cgrx_cli::git_executable())
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(root)
        .output()
        .map_err(|_| error("cgrx.invalid_repository", "Git worktree root unavailable"))?;
    let path = String::from_utf8(output.stdout)
        .ok()
        .map(|s| PathBuf::from(s.trim_end_matches(['\r', '\n'])));
    if !output.status.success() || path.and_then(|p| p.canonicalize().ok()).as_deref() != Some(root)
    {
        return Err(error(
            "cgrx.invalid_repository",
            "repo must name the Git worktree root, not a subdirectory",
        ));
    }
    Ok(())
}

fn error(kind: &str, message: &str) -> JsonRpcError {
    JsonRpcError::typed(-32602, kind, message)
}

fn record_usage(
    name: &str,
    repo_id: Option<&str>,
    cache: &str,
    response: &Value,
    started: Instant,
    (request_bytes, response_bytes): (usize, usize),
    [admission_us, open_us, reclaim_us]: [u128; 3],
) {
    let Ok(path) = std::env::var("CGRX_USAGE_LOG") else {
        return;
    };
    if let Some(parent) = Path::new(&path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let Ok(mut file) = opts.open(path) else {
        return;
    };
    let client = std::env::var("CGRX_CLIENT").unwrap_or_else(|_| "unknown".to_owned());
    let session = std::env::var("CGRX_USAGE_SESSION")
        .unwrap_or_else(|_| format!("{}-{}", client, std::process::id()));
    let data = &response["result"]["structuredContent"];
    let snapshot = &data["snapshot"];
    let ok = response.get("error").is_none() && response["result"]["isError"] != true;
    let empty = [
        "definitions",
        "candidates",
        "rows",
        "results",
        "matches",
        "usages",
    ]
    .iter()
    .find_map(|k| data[*k].as_array())
    .map(Vec::is_empty)
    .filter(|_| ok);
    let partial = ok.then(|| {
        data["partial"] == true
            || data["truncated"] == true
            || data["status"] == "partial"
            || (name == "memory_record_batch"
                && data["results"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["status"] == "error")))
            || data["definitions"]
                .as_array()
                .is_some_and(|defs| defs.iter().any(|d| d["partial"] == true))
    });
    let event = json!({
        "event":"tool_call", "timestamp_ms":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
        "client":client,"session":session,"tool":if is_public_tool(name) || bundles::NAMES.contains(&name) || assurance::NAMES.contains(&name) {name} else {"unknown"},
        "baseline_tokens":response["result"]["_meta"]["baseline_tokens"].as_u64(),
        "returned_tokens":response["result"]["_meta"]["returned_tokens"].as_u64(),
        "local_reads":response["result"]["_meta"]["local_reads"].as_u64(),
        "ok":ok,"latency_us":started.elapsed().as_micros(),"admission_us":admission_us,
        "index_open_us":open_us,"reclaim_us":reclaim_us,
        "partial":partial,"empty":empty,"analysis_cache_hit":data["analysis_cache_hit"].as_bool(),
        "request_bytes":request_bytes,"response_bytes":response_bytes,
        "repo_revision":snapshot["repo_revision"].as_str().unwrap_or(""),"graph_generation":snapshot["graph_generation"].as_u64().unwrap_or(0),
        "repo_id":repo_id,"cache":cache,"error_code":response["error"]["data"]["code"].as_str()
    });
    // Serialize before appending. Formatting a JSON Value directly can issue
    // many writes, which interleave when two worktree owners finish together.
    let line = format!("{event}\n");
    static LOG: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = file.write_all(line.as_bytes());
}
