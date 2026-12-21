//! Explicit worktree registry. Watchers signal dirtiness only. The router owns
//! all graph mutations, including idle refreshes, under normal admission limits.
use super::super::{Router, validate_root};
use super::{Event, mpsc};
use crate::resources;
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_millis(200);
const MAX_DELAY: Duration = Duration::from_secs(2);

pub(super) fn arguments(args: &[String]) -> Result<(Option<PathBuf>, Vec<String>), String> {
    let mut options = args.to_vec();
    let mut registry = None;
    if let Some(i) = options.iter().position(|v| v == "--registry") {
        let path = options.get(i + 1).ok_or("missing --registry path")?;
        if !Path::new(path).is_absolute() {
            return Err("registry path must be absolute".into());
        }
        registry = Some(PathBuf::from(path));
        options.drain(i..=i + 1);
    }
    Ok((registry, options))
}

#[derive(Default)]
struct Signal {
    first: Option<Instant>,
    due: Option<Instant>,
    events: u64,
    errors: u64,
}

struct Project {
    root: PathBuf,
    _watch: RecommendedWatcher,
    signal: Arc<Mutex<Signal>>,
    allowed: Instant,
    completed: u64,
    failed: u64,
    deferred: u64,
    elapsed_ms: u128,
    snapshot: Value,
    retries: u32,
}

fn relevant(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return true;
    };
    if relative.starts_with(".git") {
        return relative == Path::new(".git/HEAD")
            || relative.starts_with(".git/refs")
            || relative == Path::new(".git/packed-refs");
    }
    !relative.iter().any(|part| {
        matches!(
            part.to_str(),
            Some(".cgrx" | "node_modules" | ".next" | ".turbo" | "target" | "__pycache__")
        )
    })
}

impl Project {
    fn new(root: PathBuf, tx: mpsc::SyncSender<Event>) -> Result<Self, String> {
        let signal = Arc::new(Mutex::new(Signal {
            due: Some(Instant::now()),
            ..Signal::default()
        }));
        let state = signal.clone();
        let base = root.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                if let Ok(e) = &event
                    && !e.need_rescan()
                    && (e.kind.is_access()
                        || (!e.paths.is_empty() && !e.paths.iter().any(|p| relevant(&base, p))))
                {
                    return;
                }
                let mut s = state.lock().unwrap();
                let now = Instant::now();
                s.events += 1;
                s.errors += u64::from(event.is_err());
                let wake = s.due.is_none();
                let first = *s.first.get_or_insert(now);
                s.due = Some((now + QUIET).min(first + MAX_DELAY));
                if wake {
                    let _ = tx.try_send(Event::Wake);
                }
            },
            Config::default().with_follow_symlinks(false),
        )
        .map_err(|e| e.to_string())?;
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            root,
            _watch: watcher,
            signal,
            allowed: Instant::now(),
            completed: 0,
            failed: 0,
            deferred: 0,
            elapsed_ms: 0,
            snapshot: Value::Null,
            retries: 0,
        })
    }

    fn due(&self) -> Option<Instant> {
        self.signal
            .lock()
            .unwrap()
            .due
            .map(|due| due.max(self.allowed))
    }

    fn run(&mut self, router: &mut Router) {
        let now = Instant::now();
        {
            let mut s = self.signal.lock().unwrap();
            if s.due.is_none_or(|t| t.max(self.allowed) > now) {
                return;
            }
            s.first = None;
            s.due = None;
        }
        // Never reload an idle or pressure-evicted graph on a noisy file event.
        if self.completed > 0 && !router.entries.contains_key(&self.root) {
            self.deferred += 1;
            return;
        }
        let limits = resources::Limits {
            wait: Duration::ZERO,
            ..router.limits
        };
        let Ok(_permit) = resources::acquire(&limits) else {
            self.deferred += 1;
            self.allowed = now + Duration::from_secs(1);
            self.signal.lock().unwrap().due = Some(self.allowed);
            return;
        };
        let request = cgrx_mcp::JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({"name":"status","arguments":{"repo":self.root,"brief":true}}),
        };
        let previous = router
            .entries
            .get(&self.root)
            .map(|e| (e.accessed, e.last_used));
        router.client = 0;
        let result = router.call(request, &mut None, &mut "none", true);
        if let Some((accessed, last)) = previous
            && let Some(entry) = router.entries.get_mut(&self.root)
        {
            entry.accessed = accessed;
            entry.last_used = last;
        } else if let Some(entry) = router.entries.get_mut(&self.root) {
            entry.last_used = Instant::now();
        }
        router.reclaim_over_budget();
        let elapsed = now.elapsed();
        self.elapsed_ms = elapsed.as_millis();
        if let Ok(reply) = result
            && let Some(data) = reply.pointer("/result/structuredContent")
            && let Some(snapshot) = data.get("snapshot").or_else(|| data.get("at"))
        {
            self.snapshot = snapshot.clone();
            self.allowed = Instant::now()
                + if self.completed == 0 {
                    QUIET
                } else {
                    (elapsed * 2).clamp(QUIET, MAX_DELAY)
                };
            self.completed += 1;
            self.retries = 0;
        } else {
            self.failed += 1;
            self.retries += 1;
            self.allowed = Instant::now() + Duration::from_secs(1 << self.retries.min(5));
            if self.retries <= 3 {
                self.signal.lock().unwrap().due = Some(self.allowed);
            }
        }
    }
}

pub(super) struct Core(Vec<Project>);
impl Core {
    pub(super) fn new(
        registry: Option<PathBuf>,
        router: &Router,
        tx: &mpsc::SyncSender<Event>,
    ) -> Result<Self, String> {
        let Some(file) = registry else {
            return Ok(Self(Vec::new()));
        };
        if !router.transport.allows_tool("status") {
            return Err("watching requires status".into());
        }
        let meta = std::fs::metadata(&file).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return Err("registry must be a regular file up to 1 MiB".into());
        }
        let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
        let roots: Vec<PathBuf> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let mut projects: Vec<Project> = Vec::new();
        for path in roots {
            if !path.is_absolute() {
                return Err("project paths must be absolute".into());
            }
            let root = path.canonicalize().map_err(|e| e.to_string())?;
            if projects.iter().any(|p| p.root == root) {
                continue;
            }
            if projects.len() >= router.max_repos {
                return Err("registry exceeds --max-repos".into());
            }
            validate_root(&root).map_err(|_| "expected a Git worktree root")?;
            projects.push(Project::new(root, tx.clone())?);
        }
        Ok(Self(projects))
    }
    pub(super) fn wait(&self) -> Option<Duration> {
        self.0
            .iter()
            .filter_map(Project::due)
            .min()
            .map(|t| t.saturating_duration_since(Instant::now()))
    }
    pub(super) fn run_one(&mut self, router: &mut Router) {
        if let Some((i, _)) = self
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.due().map(|d| (i, d)))
            .min_by_key(|(_, d)| *d)
        {
            self.0[i].run(router);
        }
    }
    pub(super) fn inspect(&self, line: &str, router: &Router) -> Option<String> {
        if !line.contains("cgrx/core") {
            return None;
        }
        let req = serde_json::from_str::<cgrx_mcp::JsonRpcRequest>(line).ok()?;
        if req.jsonrpc != "2.0" || req.method != "cgrx/core" {
            return None;
        }
        let mut rows = Vec::new();
        for project in &self.0 {
            let signal = project.signal.lock().unwrap();
            let entry = router.entries.get(&project.root);
            let mode = match entry {
                None => "idle",
                Some(e) if e.last_used.elapsed() < Duration::from_secs(60) => "active",
                _ => "warm",
            };
            rows.push(json!({
                "root":project.root, "mode":mode, "resident":entry.is_some(),
                "pending":signal.due.is_some(), "events":signal.events, "watch_errors":signal.errors,
                "completed":project.completed, "failed":project.failed, "deferred":project.deferred,
                "elapsed_ms":project.elapsed_ms, "snapshot":project.snapshot
            }));
        }
        Some(
            json!({"jsonrpc":"2.0","id":req.id?,"result":{"projects":rows,"pid":std::process::id(),
            "budget_bytes":router.limits.memory_bytes,"reclaimed":router.reclaimed}})
            .to_string(),
        )
    }
}
