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
// Reserve admission for interactive work. Never wait here with a graph locked.
static BACKGROUND: Mutex<()> = Mutex::new(());
static TRANSPORT: Mutex<Option<Instant>> = Mutex::new(None);

fn audio_busy(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(3))
}

#[cfg(target_os = "macos")]
pub(super) fn transport(active: bool) {
    *TRANSPORT.lock().unwrap() = active.then(Instant::now);
}

fn load_per_cpu() -> Option<f64> {
    unsafe extern "C" {
        fn getloadavg(values: *mut f64, count: i32) -> i32;
    }
    let mut value = 0.0;
    // SAFETY: the OS writes at most one double into the supplied buffer.
    let count = unsafe { getloadavg(&mut value, 1) };
    let cpus = std::thread::available_parallelism().ok()?.get();
    (count == 1 && value.is_finite() && value >= 0.0).then_some(value / cpus as f64)
}

#[cfg(target_os = "macos")]
pub(crate) fn memory_pressure() -> i32 {
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const std::ffi::c_char,
            old: *mut i32,
            len: *mut usize,
            new: *const u8,
            newlen: usize,
        ) -> i32;
    }
    let mut level = 0;
    let mut size = std::mem::size_of::<i32>();
    // SAFETY: read-only query into an integer buffer with its exact size.
    let rc = unsafe {
        sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            &mut level,
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc == 0 { level } else { 1 }
}

#[cfg(target_os = "macos")]
fn low_memory() -> bool {
    memory_pressure() > 1
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn memory_pressure() -> i32 {
    if low_memory() { 4 } else { 1 }
}

#[cfg(target_os = "linux")]
fn low_memory() -> bool {
    let Ok(data) = std::fs::read_to_string("/proc/meminfo") else {
        return false;
    };
    let kb = |key: &str| {
        data.lines()
            .find_map(|s| s.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    matches!((kb("MemAvailable:"),kb("MemTotal:")),(Some(free),Some(total)) if free<total/10)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn low_memory() -> bool {
    false
}

fn policy(load: Option<f64>, memory: bool) -> (&'static str, Duration) {
    if memory {
        ("memory", Duration::from_millis(1200))
    } else if load.is_some_and(|n| n >= 1.0) {
        ("cpu", Duration::from_millis(450))
    } else {
        ("normal", QUIET)
    }
}

fn pressure_retry(delay: Duration, attempt: u32) -> Option<Duration> {
    (attempt < 3).then(|| delay * (1 << attempt))
}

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
    pressure_retries: u32,
}

struct Project {
    root: PathBuf,
    _watch: RecommendedWatcher,
    signal: Arc<Mutex<Signal>>,
    allowed: Instant,
    completed: u64,
    failed: u64,
    deferred: u64,
    load: Option<f64>,
    pressure: &'static str,
    throttled: u64,
    elapsed_ms: u128,
    snapshot: Value,
    retries: u32,
}

fn git_watch_paths(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let output = std::process::Command::new(cgrx_cli::git_executable())
        .current_dir(root)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut paths = std::str::from_utf8(&output.stdout).ok()?.lines();
    let admin = Path::new(paths.next()?).canonicalize().ok()?;
    let common = Path::new(paths.next()?).canonicalize().ok()?;
    paths.next().is_none().then_some((admin, common))
}

fn relevant(root: &Path, git_paths: Option<&(PathBuf, PathBuf)>, path: &Path) -> bool {
    if let Some((admin, common)) = git_paths
        && (path.starts_with(admin) || path.starts_with(common))
    {
        return path == admin.join("HEAD")
            || path == common.join("packed-refs")
            || path.starts_with(common.join("refs"));
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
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
        let git_paths = git_watch_paths(&root);
        let event_git_paths = git_paths.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                if let Ok(e) = &event
                    && !e.need_rescan()
                    && (e.kind.is_access()
                        || (!e.paths.is_empty()
                            && !e
                                .paths
                                .iter()
                                .any(|p| relevant(&base, event_git_paths.as_ref(), p))))
                {
                    return;
                }
                let mut s = state.lock().unwrap();
                let now = Instant::now();
                s.events += 1;
                s.errors += u64::from(event.is_err());
                s.pressure_retries = 0;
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
        if let Some((admin, common)) = git_paths {
            let refs = common.join("refs");
            let paths = [
                (Some(&admin), RecursiveMode::NonRecursive),
                (
                    (admin != common).then_some(&common),
                    RecursiveMode::NonRecursive,
                ),
                (Some(&refs), RecursiveMode::Recursive),
            ];
            for (path, mode) in paths {
                if let Some(path) = path
                    && !path.starts_with(&root)
                    && watcher.watch(path, mode).is_err()
                {
                    signal.lock().unwrap().errors += 1;
                }
            }
        }
        Ok(Self {
            root,
            _watch: watcher,
            signal,
            // Let the first interactive requests claim permits before registry warmup.
            allowed: Instant::now() + QUIET,
            completed: 0,
            failed: 0,
            deferred: 0,
            load: None,
            pressure: "normal",
            throttled: 0,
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

    fn satisfy_initial_warmup(&mut self, snapshot: &Value) {
        let mut signal = self.signal.lock().unwrap();
        if signal.events == 0 && self.completed == 0 && signal.due.take().is_some() {
            self.snapshot = snapshot.clone();
        }
    }

    fn run(&mut self, router: &mut Router, restoring: bool) {
        let now = Instant::now();
        {
            let mut s = self.signal.lock().unwrap();
            if s.due.is_none_or(|t| t.max(self.allowed) > now) {
                return;
            }
            self.load = load_per_cpu();
            let near_limit = router
                .footprint()
                .is_some_and(|n| n >= router.limits.memory_bytes / 10 * 9);
            let system_memory_pressure = low_memory();
            let (pressure, delay) = if audio_busy(*TRANSPORT.lock().unwrap(), now) {
                ("audio", Duration::from_millis(500))
            } else {
                policy(self.load, near_limit || system_memory_pressure)
            };
            self.pressure = pressure;
            s.first = None;
            s.due = None;
            let initial_soft_limit = pressure == "memory"
                && !system_memory_pressure
                && !restoring
                && self.completed == 0;
            if pressure != "normal" && !initial_soft_limit {
                if let Some(delay) = pressure_retry(delay, s.pressure_retries) {
                    self.allowed = now + delay;
                    s.due = Some(self.allowed);
                    s.pressure_retries += 1;
                    self.throttled += 1;
                    return;
                }
                // Persistent CPU load may delay a burst, but one job still gets a turn.
                if pressure != "cpu" {
                    self.throttled += 1;
                    return;
                }
            }
            s.pressure_retries = 0;
        }
        // Even a delayed initial warmup must not evict a foreground borrower.
        if !restoring
            && (self.completed > 0 || !router.entries.is_empty())
            && !router.entries.contains_key(&self.root)
        {
            self.deferred += 1;
            return;
        }
        let Ok(_background) = BACKGROUND.try_lock() else {
            self.deferred += 1;
            self.allowed = now + QUIET;
            self.signal.lock().unwrap().due = Some(self.allowed);
            return;
        };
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
    pub(super) fn satisfy_initial_warmup(&mut self, root: &Path, status: &Value) {
        if let Some(snapshot) = status.get("snapshot").or_else(|| status.get("at"))
            && let Some(project) = self.0.iter_mut().find(|project| project.root == root)
        {
            project.satisfy_initial_warmup(snapshot);
        }
    }

    pub(super) fn roots(
        registry: Option<PathBuf>,
        router: &Router,
    ) -> Result<Vec<PathBuf>, String> {
        let Some(file) = registry else {
            return Ok(Vec::new());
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
        let mut projects = Vec::new();
        for path in roots {
            if !path.is_absolute() {
                return Err("project paths must be absolute".into());
            }
            let root = path.canonicalize().map_err(|e| e.to_string())?;
            if projects.contains(&root) {
                continue;
            }
            if projects.len() >= router.max_repos {
                return Err("registry exceeds --max-repos".into());
            }
            validate_root(&root).map_err(|_| "expected a Git worktree root")?;
            projects.push(root);
        }
        Ok(projects)
    }
    pub(super) fn new(root: Option<PathBuf>, tx: mpsc::SyncSender<Event>) -> Result<Self, String> {
        Ok(Self(
            root.map(|r| Project::new(r, tx))
                .transpose()?
                .into_iter()
                .collect(),
        ))
    }
    pub(super) fn wait(&self) -> Option<Duration> {
        self.0
            .iter()
            .filter_map(Project::due)
            .min()
            .map(|t| t.saturating_duration_since(Instant::now()))
    }
    pub(super) fn run_one(
        &mut self,
        router: &mut Router,
        started: Instant,
        last_use: Option<Instant>,
    ) {
        if let Some((i, _)) = self
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.due().map(|d| (i, d)))
            .min_by_key(|(_, d)| *d)
        {
            let project = &mut self.0[i];
            // Debounce the first burst without starving watches under sustained load.
            if project.completed == 0
                && let Some(last) = last_use
            {
                project.allowed = project.allowed.max((last + QUIET).min(started + MAX_DELAY));
            }
            project.run(router, false);
        }
    }
    pub(super) fn recoverable(&self, router: &Router) -> bool {
        router
            .last_eviction
            .as_ref()
            .is_some_and(|(path, cause, size, at)| {
                *cause == "memory_budget"
                    && *size > 0
                    && at.elapsed() < router.limits.idle
                    && !router.entries.contains_key(path)
                    && self.0.iter().any(|p| &p.root == path)
            })
    }

    pub(super) fn rewarm(&mut self, router: &mut Router) {
        if !self.recoverable(router) {
            return;
        }
        let Some((path, _, size, at)) = &router.last_eviction else {
            return;
        };
        // Avoid evict/reload loops and reserve space for foreground work.
        if !can_restore(
            at.elapsed(),
            router.footprint(),
            *size,
            router.limits.memory_bytes,
        ) || low_memory()
            || router.entries.len() >= router.max_repos
        {
            return;
        }
        if let Some(project) = self.0.iter_mut().find(|p| p.root == *path) {
            project.signal.lock().unwrap().due = Some(Instant::now());
            project.run(router, true);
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
            let resident = entry
                .and_then(|e| e.backend.worker_pid())
                .and_then(resources::footprint_for);
            let evicted = router
                .last_eviction
                .as_ref()
                .filter(|(p, _, _, _)| p == &project.root)
                .map(|(_, reason, _, _)| *reason);
            let recommendation = if project.failed > 0 && project.retries > 0 {
                "check_index_refresh"
            } else if entry.is_none() && evicted == Some("memory_budget") {
                "reduce_active_graphs_or_review_budget"
            } else if matches!(project.pressure, "cpu" | "audio") {
                "defer_background_indexing"
            } else {
                "none"
            };
            let mode = match entry {
                None => "idle",
                Some(e) if e.last_used.elapsed() < Duration::from_secs(60) => "active",
                _ => "warm",
            };
            rows.push(json!({
                "root":project.root, "mode":mode, "resident":entry.is_some(),
                "resident_bytes":resident,"last_eviction":evicted,"recommendation":recommendation,
                "memory_store_bytes":project.root.join(".cgrx/memory/agent.mv2").symlink_metadata().ok().filter(|m|m.is_file()).map(|m|m.len()),
                "pending":signal.due.is_some(), "events":signal.events, "watch_errors":signal.errors,
                "pressure":project.pressure, "load_per_cpu":project.load,"throttled":project.throttled,
                "completed":project.completed, "failed":project.failed, "deferred":project.deferred,
                "elapsed_ms":project.elapsed_ms, "snapshot":project.snapshot
            }));
        }
        let workers=router.entries.values().map(|e|json!({
            "repo_id":e.repo_id,"resident_bytes":e.backend.worker_pid().and_then(resources::footprint_for),
            "idle_seconds":e.last_used.elapsed().as_secs()
        })).collect::<Vec<_>>();
        Some(
            json!({"jsonrpc":"2.0","id":req.id?,"result":{"projects":rows,"workers":workers,"pid":std::process::id(),
            "footprint_bytes":router.footprint(),"budget_bytes":router.limits.memory_bytes,"reclaimed":router.reclaimed}})
            .to_string(),
        )
    }
}

fn can_restore(age: Duration, used: Option<u64>, size: u64, budget: u64) -> bool {
    age >= Duration::from_secs(10)
        && used.is_some_and(|n| n.saturating_add(size) <= budget / 10 * 8)
}

#[test]
fn initial_warmup_leaves_the_first_admission_window_for_clients() {
    let root = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let project = Project::new(root.path().to_owned(), tx).unwrap();
    assert!(project.due().unwrap() >= start + QUIET);
}

#[test]
fn foreground_status_only_satisfies_warmup_without_watch_events() {
    let root = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::sync_channel(1);
    let mut project = Project::new(root.path().to_owned(), tx).unwrap();
    let snapshot = json!("fresh");
    let pending = project.due().unwrap();
    project.signal.lock().unwrap().events = 1;
    project.satisfy_initial_warmup(&snapshot);
    assert_eq!(project.due(), Some(pending));
    project.signal.lock().unwrap().events = 0;
    project.satisfy_initial_warmup(&snapshot);
    assert_eq!(project.due(), None);
    assert_eq!(project.snapshot, snapshot);
}

#[test]
fn linked_worktree_git_ref_changes_schedule_background_refresh() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().join("base");
    let linked = repo.path().join("linked");
    std::fs::create_dir(&root).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let output = std::process::Command::new(cgrx_cli::git_executable())
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.name", "CGRX Test"]);
    git(&root, &["config", "user.email", "test@example.invalid"]);
    git(&root, &["commit", "--allow-empty", "-qm", "base"]);
    git(
        &root,
        &["worktree", "add", "-qb", "linked", linked.to_str().unwrap()],
    );
    let (tx, rx) = mpsc::sync_channel(4);
    let project = Project::new(linked, tx).unwrap();
    project.signal.lock().unwrap().due = None;
    git(&root, &["update-ref", "-d", "refs/heads/linked"]);
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(3)),
        Ok(Event::Wake)
    ));
    assert!(project.due().is_some());
}

#[test]
fn background_restore_reserves_headroom_and_waits_for_pressure_to_pass() {
    let ready = Duration::from_secs(10);
    assert!(!can_restore(QUIET, Some(300), 400, 1000));
    assert!(!can_restore(ready, None, 400, 1000));
    assert!(!can_restore(ready, Some(401), 400, 1000));
    assert!(can_restore(ready, Some(400), 400, 1000));
}

#[test]
fn transport_defers_only_recent_background_work() {
    let start = Instant::now();
    assert!(audio_busy(Some(start), start));
    assert!(!audio_busy(Some(start), start + Duration::from_secs(4)));
    assert!(!audio_busy(None, start));
}

#[test]
fn pressure_is_bounded_and_memory_has_priority() {
    assert_eq!(pressure_retry(QUIET, 0), Some(QUIET));
    assert_eq!(pressure_retry(QUIET, 2), Some(QUIET * 4));
    assert_eq!(pressure_retry(QUIET, 3), None);
    assert_eq!(policy(None, false), ("normal", QUIET));
    assert_eq!(policy(Some(0.9), false), ("normal", QUIET));
    assert_eq!(
        policy(Some(1.0), false),
        ("cpu", Duration::from_millis(450))
    );
    assert_eq!(
        policy(Some(2.0), true),
        ("memory", Duration::from_millis(1200))
    );
}
