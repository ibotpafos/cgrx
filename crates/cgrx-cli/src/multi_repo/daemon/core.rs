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
fn low_memory() -> bool {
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
    rc == 0 && level > 1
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
    load: Option<f64>,
    pressure: &'static str,
    throttled: u64,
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

    fn run(&mut self, router: &mut Router) {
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
            let (pressure, delay) = policy(self.load, near_limit || low_memory());
            self.pressure = pressure;
            if let Some(first) = s.first
                && now < first + delay
            {
                self.allowed = first + delay;
                self.throttled += 1;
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
                "pressure":project.pressure, "load_per_cpu":project.load,"throttled":project.throttled,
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

#[test]
fn pressure_is_bounded_and_memory_has_priority() {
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
