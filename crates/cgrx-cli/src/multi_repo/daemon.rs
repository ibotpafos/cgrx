//! One process, ordered dispatch within each graph owner.
use super::{
    Router, advertised_tools_schema, code_mode_bridge, configured, idle_wait, maintain, read_frames,
};
use cgrx_code_mode::{
    DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome, ensure_private_dir,
};
use cgrx_mcp::{JsonRpcResponse, McpMode};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::io::{self, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
mod core;
pub(super) use core::memory_pressure;

fn private(path: &Path) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { geteuid() };
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = parent.symlink_metadata()?;
    if !path.is_absolute() || !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "use an absolute socket in your own 0700 directory",
        ));
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid => Ok(()),
        Ok(_) => Err(io::Error::other("refusing non-socket or foreign endpoint")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn doctor(path: &str) -> Result<(), String> {
    let inspect = || -> io::Result<Value> {
        use std::io::{BufRead, Read};
        private(Path::new(path))?;
        let mut stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"cgrx/core","params":{}})
        )?;
        let mut line = String::new();
        BufReader::new(stream)
            .take(4 * 1024 * 1024)
            .read_line(&mut line)?;
        let mut reply: Value = serde_json::from_str(&line)?;
        if !reply["result"]["projects"].is_array() {
            return Err(io::Error::other("daemon diagnostics unavailable"));
        }
        Ok(reply["result"].take())
    };
    println!("{}", inspect().map_err(|e| e.to_string())?);
    Ok(())
}

pub(in crate::multi_repo) fn client(path: &Path) -> io::Result<()> {
    private(path)?;
    let mut socket = UnixStream::connect(path)?;
    let mut writer = socket.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut writer);
        let _ = writer.shutdown(Shutdown::Write);
    });
    io::copy(&mut socket, &mut io::stdout().lock())?;
    Ok(())
}

pub(crate) fn connect(path: &str) -> Result<(), String> {
    client(Path::new(path)).map_err(|e| e.to_string())
}

type OpenInterval = Option<(Instant, Instant)>;
type Reply = (String, OpenInterval);

#[derive(Default)]
struct Slot {
    resident: Option<PathBuf>,
    used: Option<Instant>,
    pending: Vec<std::sync::Weak<PathBuf>>,
    background: bool,
}

type Slots = Arc<std::sync::Mutex<Vec<Slot>>>;

struct Request {
    queued: Instant,
    // Lives through queueing and dispatch, including cancellation and disconnect.
    reservation: Option<Arc<PathBuf>>,
    client: u64,
    line: String,
    skip_refresh: bool,
    reply: mpsc::SyncSender<Reply>,
}

enum Event {
    Frame(Request),
    Brief(Request, mpsc::SyncSender<()>),
    Wake,
    Stopped,
}

struct Routes {
    brief_wait: Duration,
    memory: Vec<mpsc::SyncSender<Event>>,
    projects: Vec<(Option<PathBuf>, mpsc::SyncSender<Event>)>,
    slots: Slots,
    handshake: std::sync::Mutex<Router>,
    mode: McpMode,
    dispatcher_config: DispatcherConfig,
    underlying_tools: Vec<Value>,
}
impl Routes {
    fn call(&self, client: u64, line: String) -> Option<String> {
        let ask = |(index, reservation): (usize, Option<Arc<PathBuf>>), line: String| {
            let (reply, rx) = mpsc::sync_channel(1);
            self.projects[index]
                .1
                .send(Event::Frame(Request {
                    queued: Instant::now(),
                    reservation,
                    client,
                    line,
                    skip_refresh: false,
                    reply,
                }))
                .ok()?;
            rx.recv().ok().map(|(line, _)| line)
        };
        let Ok(request) = serde_json::from_str::<cgrx_mcp::JsonRpcRequest>(&line) else {
            return ask((0, None), line);
        };
        if self.mode == McpMode::Code
            && request.method == "tools/list"
            && request.jsonrpc == "2.0"
            && let Some(id) = request.id
        {
            return Some(
                serde_json::to_string(&JsonRpcResponse::success(
                    id,
                    json!({ "tools": advertised_tools_schema(true) }),
                ))
                .expect("tools/list response"),
            );
        }
        // A new stdio client must not wait for an unrelated repository to
        // finish loading before it can discover the server's tools.
        if matches!(
            request.method.as_str(),
            "ping" | "initialize" | "tools/list" | "notifications/initialized"
        ) {
            return Some(self.handshake.lock().ok()?.dispatch(&line));
        }
        if request.method == "tools/call"
            && (super::checkpoint(&request.params)
                || (request.params["name"] == "status"
                    && request.params["arguments"]["brief"] == true))
        {
            return self
                .enqueue(client, serde_json::from_str(&line).ok()?, false)?
                .recv()
                .ok()
                .map(|(line, _)| line);
        }
        if request.method == "cgrx/core" && request.jsonrpc == "2.0" && request.id.is_some() {
            let deadline = Instant::now() + Duration::from_millis(150);
            let mut pending = Vec::new();
            let mut busy = Vec::new();
            for (root, tx) in &self.projects {
                let (reply, rx) = mpsc::sync_channel(1);
                let event = Event::Frame(Request {
                    queued: Instant::now(),
                    reservation: None,
                    client,
                    line: line.clone(),
                    skip_refresh: false,
                    reply,
                });
                match tx.try_send(event) {
                    Ok(()) => pending.push((root, rx)),
                    Err(mpsc::TrySendError::Full(_)) => {
                        busy.push(json!({"root":root,"queue":"full"}))
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => return None,
                }
            }
            let mut result =
                json!({"projects":[],"workers":[],"reclaimed":0,"pid":std::process::id()});
            for (root, rx) in pending {
                let (line, _) =
                    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(reply) => reply,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            busy.push(json!({"root":root,"queue":"waiting"}));
                            continue;
                        }
                    };
                let mut part = serde_json::from_str::<Value>(&line).ok()?;
                for key in ["workers", "projects"] {
                    result[key]
                        .as_array_mut()?
                        .append(part["result"][key].as_array_mut()?);
                }
                for key in ["budget_bytes", "footprint_bytes"] {
                    result[key] = part["result"][key].take();
                }
                result["reclaimed"] =
                    json!(result["reclaimed"].as_u64()? + part["result"]["reclaimed"].as_u64()?);
            }
            if !busy.is_empty() {
                result["partial"] = json!(true);
                result["busy"] = json!(busy);
            }
            return Some(json!({"jsonrpc":"2.0","id":request.id,"result":result}).to_string());
        }
        ask(self.route(&request.params), line)
    }

    fn route(&self, params: &Value) -> (usize, Option<Arc<PathBuf>>) {
        let Some(root) = params
            .pointer("/arguments/repo")
            .and_then(Value::as_str)
            .map(Path::new)
            .filter(|p| p.is_absolute())
            .and_then(|p| p.canonicalize().ok())
        else {
            return (0, None);
        };
        let registered = self
            .projects
            .iter()
            .position(|(p, _)| p.as_ref() == Some(&root));
        if super::checkpoint(params) {
            // Checkpoint ordering must not depend on graph eviction.
            let index = registered.unwrap_or_else(|| {
                BuildHasherDefault::<DefaultHasher>::default().hash_one(&root) as usize
                    % self.projects.len()
            });
            return (index, None);
        }
        let mut slots = self.slots.lock().unwrap();
        slots.resize_with(self.projects.len(), Slot::default);
        for slot in slots.iter_mut() {
            slot.pending.retain(|p| p.strong_count() != 0);
        }
        // Never split one worktree across owners, even while its graph is opening.
        let index = registered
            .or_else(|| {
                slots.iter().position(|s| {
                    s.pending
                        .iter()
                        .any(|p| p.upgrade().is_some_and(|p| *p == root))
                })
            })
            .or_else(|| {
                slots
                    .iter()
                    .position(|s| s.resident.as_ref() == Some(&root))
            })
            .unwrap_or_else(|| {
                (0..slots.len())
                    .min_by_key(|&i| {
                        let s = &slots[i];
                        let home = self.projects[i].0.as_ref();
                        // Give foreground registry reads a minute of cache affinity.
                        let protected = home.is_some()
                            && home == s.resident.as_ref()
                            && s.used
                                .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
                        (
                            s.pending.len() + usize::from(s.background),
                            protected,
                            s.resident.is_some() && s.used.is_some(),
                            s.used,
                            home.is_some(),
                            i,
                        )
                    })
                    .unwrap()
            });
        let root = Arc::new(root);
        let slot = &mut slots[index];
        slot.used = Some(Instant::now());
        slot.pending.push(Arc::downgrade(&root));
        (index, Some(root))
    }

    fn enqueue(
        &self,
        client: u64,
        frame: Value,
        skip_refresh: bool,
    ) -> Option<mpsc::Receiver<Reply>> {
        let (index, reservation) = self.route(&frame["params"]);
        let (reply, rx) = mpsc::sync_channel(1);
        let sender = if super::checkpoint(&frame["params"]) {
            &self.memory[index]
        } else {
            &self.projects[index].1
        };
        let request = Request {
            queued: Instant::now(),
            reservation,
            client,
            line: frame.to_string(),
            skip_refresh,
            reply,
        };
        if frame["params"]["name"] == "status"
            && frame["params"]["arguments"]["brief"] == true
            && frame["jsonrpc"] == "2.0"
            && frame.get("id").is_some()
        {
            // A rendezvous prevents timed-out probes from starting a late refresh.
            let (start, accepted) = mpsc::sync_channel(0);
            let deadline = Instant::now() + self.brief_wait;
            let mut event = Event::Brief(request, start);
            let mut backoff = Duration::from_millis(2);
            let queue = loop {
                match sender.try_send(event) {
                    Err(mpsc::TrySendError::Disconnected(_)) => return None,
                    Err(mpsc::TrySendError::Full(pending)) => {
                        // Only retry a frame that never entered the queue.
                        event = pending;
                        std::thread::sleep(
                            backoff.min(deadline.saturating_duration_since(Instant::now())),
                        );
                        if Instant::now() >= deadline {
                            break "full";
                        }
                        backoff = (backoff * 2).min(Duration::from_millis(50));
                    }
                    Ok(()) => match accepted
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(()) => return Some(rx),
                        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                        Err(mpsc::RecvTimeoutError::Timeout) => break "waiting",
                    },
                }
            };
            let mut error = cgrx_mcp::JsonRpcError::typed(
                -32020,
                "cgrx.resource_busy",
                "project owner busy; retry brief status after indexing",
            );
            let data = error.data.as_mut()?;
            data["request_started"] = json!(false);
            data["queue"] = json!(queue);
            let response = JsonRpcResponse::error(frame["id"].clone(), error);
            let (reply, rx) = mpsc::sync_channel(1);
            reply
                .send((serde_json::to_string(&response).ok()?, None))
                .ok()?;
            return Some(rx);
        }
        sender.send(Event::Frame(request)).ok()?;
        Some(rx)
    }
}

#[test]
fn unregistered_graphs_use_separate_owners_from_registered_and_each_other() {
    let roots = tempfile::tempdir().unwrap();
    let paths = ["registered", "first", "second"].map(|name| {
        let path = roots.path().join(name);
        fs::create_dir(&path).unwrap();
        path.canonicalize().unwrap()
    });
    let template = Router::new(3, super::ResponseProfile::Full, super::Toolset::Full);
    let mut receivers = Vec::new();
    let projects = (0..3)
        .map(|index| {
            let (tx, rx) = mpsc::sync_channel(1);
            receivers.push(rx);
            ((index == 0).then(|| paths[0].clone()), tx)
        })
        .collect();
    let routes = Routes {
        brief_wait: Duration::from_secs(2),
        memory: vec![],
        projects,
        mode: template.mode,
        dispatcher_config: template.dispatcher_config(),
        underlying_tools: template.classic_tools_schema(),
        slots: Slots::default(),
        handshake: std::sync::Mutex::new(template),
    };

    std::thread::scope(|scope| {
        for (index, rx) in receivers.into_iter().enumerate() {
            let slots = routes.slots.clone();
            scope.spawn(move || {
                while let Ok(event) = rx.recv_timeout(Duration::from_secs(2)) {
                    if let Event::Frame(r) | Event::Brief(r, _) = &event {
                        slots.lock().unwrap()[index].resident = r.reservation.as_deref().cloned();
                    }
                    match event {
                        Event::Frame(request) => {
                            request.reply.send((index.to_string(), None)).unwrap()
                        }
                        Event::Brief(request, start) => {
                            start.send(()).unwrap();
                            request.reply.send((index.to_string(), None)).unwrap();
                        }
                        _ => panic!("unexpected event"),
                    }
                }
            });
        }
        for (index, repo) in paths.iter().enumerate() {
            for brief in [false, true] {
                let frame = json!({"jsonrpc":"2.0","id":9,"method":"tools/call",
                    "params":{"name":"status","arguments":{"repo":repo,"brief":brief}}});
                assert_eq!(routes.call(1, frame.to_string()), Some(index.to_string()));
            }
        }
        let route = |path: &Path| routes.route(&json!({"arguments":{"repo":path}}));
        let (busy, hold) = route(&paths[1]);
        let (other, second) = route(&paths[2]);
        assert_ne!(busy, other);
        drop(second);
        let (borrowed, pending) = route(roots.path());
        assert_eq!(borrowed, other);
        assert_eq!(route(&roots.path().join(".")).0, borrowed);
        assert_eq!(route(&paths[1]).0, busy);
        drop((hold, pending));
        drop(routes);
    });
}

#[test]
fn brief_status_survives_cold_owner_and_queue_pressure() {
    let template = Router::new(1, super::ResponseProfile::Full, super::Toolset::Full);
    let (tx, mut rx) = mpsc::sync_channel(1);
    let (memory, _checkpoints) = mpsc::sync_channel(1);
    let routes = Routes {
        brief_wait: Duration::from_secs(2),
        memory: vec![memory],
        projects: vec![(None, tx.clone())],
        mode: template.mode,
        dispatcher_config: template.dispatcher_config(),
        underlying_tools: template.classic_tools_schema(),
        slots: Slots::default(),
        handshake: std::sync::Mutex::new(template),
    };
    for full in [false, true] {
        if full {
            tx.send(Event::Wake).unwrap();
        }
        std::thread::scope(|scope| {
            let rx = &mut rx;
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(220));
                if full {
                    assert!(matches!(rx.try_recv(), Ok(Event::Wake)));
                }
                let Event::Brief(req, start) = rx.recv_timeout(Duration::from_secs(1)).unwrap()
                else {
                    panic!("expected exactly one status");
                };
                start.send(()).unwrap();
                req.reply.send(("fresh".into(), None)).unwrap();
            });
            let frame = json!({"jsonrpc":"2.0","id":9,"method":"tools/call",
                "params":{"name":"status","arguments":{"brief":true}}});
            assert_eq!(routes.call(1, frame.to_string()).as_deref(), Some("fresh"));
        });
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn busy_owner_bounds_diagnostics_and_brief_status_but_accepts_checkpoints() {
    let template = Router::new(1, super::ResponseProfile::Full, super::Toolset::Full);
    let (tx, rx) = mpsc::sync_channel(1);
    let (memory, checkpoints) = mpsc::sync_channel(1);
    let routes = Routes {
        brief_wait: Duration::from_millis(150),
        memory: vec![memory],
        projects: vec![(None, tx)],
        mode: template.mode,
        dispatcher_config: template.dispatcher_config(),
        underlying_tools: template.classic_tools_schema(),
        slots: Slots::default(),
        handshake: std::sync::Mutex::new(template),
    };
    let start = Instant::now();
    let call = |method: &str, params: Value| {
        let frame = json!({"jsonrpc":"2.0","id":9,"method":method,"params":params});
        serde_json::from_str::<Value>(&routes.call(1, frame.to_string()).unwrap()).unwrap()
    };
    let report = call("cgrx/core", json!({}));
    assert_eq!(report["result"]["busy"][0]["queue"], "waiting");
    let status = call(
        "tools/call",
        json!({"name":"status","arguments":{"brief":true}}),
    );
    assert_eq!(status["error"]["data"]["code"], "cgrx.resource_busy");
    assert_eq!(status["error"]["data"]["request_started"], false);
    assert_eq!(status["error"]["data"]["queue"], "full");
    assert!(matches!(rx.try_recv(), Ok(Event::Frame(_))));
    let status = call(
        "tools/call",
        json!({"name":"status","arguments":{"brief":true}}),
    );
    assert_eq!(status["error"]["data"]["queue"], "waiting");
    let Event::Brief(_, start_signal) = rx.try_recv().unwrap() else {
        panic!("expected a queued brief status");
    };
    assert!(start_signal.send(()).is_err());
    let frame = json!({"params":{"name":"memory_recall","arguments":{
        "task_id":"task","memory_kind":"working","include_code":false}}});
    let _reply = routes.enqueue(1, frame, false).unwrap();
    assert!(matches!(checkpoints.try_recv(), Ok(Event::Frame(_))));
    assert!(start.elapsed() < Duration::from_secs(1));
}

struct DaemonClientDispatcher<'a> {
    last_open: std::rc::Rc<std::cell::Cell<OpenInterval>>,
    client: u64,
    routes: &'a Routes,
    next_id: u64,
    #[cfg(target_os = "macos")]
    computer: &'a mut Vec<crate::computer::Computer>,
    #[cfg(target_os = "macos")]
    browser: &'a mut Option<crate::computer::Computer>,
}

impl ToolDispatcher for DaemonClientDispatcher<'_> {
    fn last_index_open(&self) -> OpenInterval {
        self.last_open.get()
    }
    fn config(&self) -> &DispatcherConfig {
        &self.routes.dispatcher_config
    }

    fn call_underlying_tool(
        &mut self,
        name: &str,
        arguments: Value,
        skip_refresh: bool,
    ) -> Result<ToolOutcome, ToolError> {
        #[cfg(target_os = "macos")]
        if name == "browser" {
            return crate::computer::browser(
                self.browser,
                &self.routes.dispatcher_config,
                arguments,
            );
        }
        #[cfg(target_os = "macos")]
        if name == "computer" {
            let mut outcome = crate::computer::dispatch(
                self.computer,
                &self.routes.dispatcher_config,
                arguments,
            )?;
            if let Some(data) = outcome.data.as_object_mut()
                && let Some(Value::Bool(active)) = data.remove("logicTransportActive")
            {
                core::transport(active);
            }
            return Ok(outcome);
        }
        self.submit(name, &arguments, skip_refresh)()
    }

    fn queue_read(
        &mut self,
        name: &str,
        args: &Value,
        skip_refresh: bool,
    ) -> Option<cgrx_code_mode::PendingRead> {
        (self.routes.projects.len() > 1).then(|| self.submit(name, args, skip_refresh))
    }
}

impl DaemonClientDispatcher<'_> {
    fn submit(
        &mut self,
        name: &str,
        arguments: &Value,
        skip_refresh: bool,
    ) -> cgrx_code_mode::PendingRead {
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": "2.0", "id": self.next_id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        });
        let rx = self.routes.enqueue(self.client, frame, skip_refresh);
        let last_open = self.last_open.clone();
        Box::new(move || {
            let (reply, open) = rx.and_then(|rx| rx.recv().ok()).ok_or_else(|| ToolError {
                code: "cgrx.daemon_disconnected".to_owned(),
                message: "daemon project owner stopped responding".to_owned(),
                data: None,
            })?;
            last_open.set(open);
            code_mode_bridge::parse_classic_tool_response(&reply)
        })
    }
}

fn handle(mut stream: UnixStream, client: u64, routes: Arc<Routes>) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let reader = BufReader::new(stream.try_clone()?);
    let mut session: Option<code_mode_bridge::LazyCodeModeSession> = if routes.mode == McpMode::Code
    {
        match code_mode_bridge::LazyCodeModeSession::new(
            routes.dispatcher_config.clone(),
            routes.underlying_tools.clone(),
        ) {
            Ok(s) => Some(s),
            Err(error) => {
                let _ = writeln!(
                    stream,
                    "{}",
                    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":format!("code mode init failed: {error}")}})
                );
                return Ok(());
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let mut computer = Vec::new();
    #[cfg(target_os = "macos")]
    let mut browser = None;
    read_frames(reader, |frame| {
        let response = match frame {
            Err(message) => {
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":message}})
                    .to_string()
            }
            Ok(line) if line.trim().is_empty() => return true,
            Ok(line) => {
                if let Some(code_session) = session.as_mut() {
                    let mut dispatcher = DaemonClientDispatcher {
                        last_open: Default::default(),
                        client,
                        routes: &routes,
                        next_id: 0,
                        #[cfg(target_os = "macos")]
                        computer: &mut computer,
                        #[cfg(target_os = "macos")]
                        browser: &mut browser,
                    };
                    let mut disconnected = false;
                    let answer = code_mode_bridge::dispatch_code_mode_line(
                        &line,
                        code_session,
                        &mut dispatcher,
                        |disp, raw| match disp.routes.call(disp.client, raw.to_owned()) {
                            Some(reply) => reply,
                            None => {
                                disconnected = true;
                                String::new()
                            }
                        },
                    );
                    if disconnected {
                        return false;
                    }
                    answer
                } else {
                    let Some(answer) = routes.call(client, line) else {
                        return false;
                    };
                    answer
                }
            }
        };
        response.is_empty() || writeln!(stream, "{response}").is_ok()
    });
    Ok(())
}

fn bind(path: &Path) -> io::Result<(UnixListener, File)> {
    private(path)?;
    let lock = File::open(path.parent().unwrap())?;
    lock.try_lock()
        .map_err(|_| io::Error::other("daemon directory already in use"))?;
    if path.exists() {
        match UnixStream::connect(path) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(path)?,
            _ => return Err(io::Error::other("socket already in use")),
        }
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, lock))
}

pub(crate) fn daemon(path: &str, args: &[String]) -> Result<(), String> {
    // macOS reads the allocator policy before main. Like the isolated worker,
    // give back temporary graph pages instead of retaining them between calls.
    #[cfg(target_os = "macos")]
    if std::env::var_os("MallocSpaceEfficient").is_none() {
        use std::os::unix::process::CommandExt;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        return Err(std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env("MallocSpaceEfficient", "1")
            .exec()
            .to_string());
    }
    let (registry, options) = core::arguments(args)?;
    let template = configured(&options, true)?;
    let roots = core::Core::roots(registry, &template)?;
    let mut projects = Vec::new();
    let mut memory = Vec::new();
    let mut owners = Vec::new();
    for i in 0..template.max_repos {
        let root = roots.get(i).cloned();
        let mut router = Router::new(1, template.response_profile, template.toolset);
        router.limits = template.limits;
        router.registered = root.clone();
        let (tx, rx) = mpsc::sync_channel(8);
        let core = core::Core::new(root.clone(), tx.clone())?;
        projects.push((root, tx));
        owners.push((i, router, core, rx));
        // A slow graph refresh must not block an unrelated checkpoint.
        let (tx, rx) = mpsc::sync_channel(8);
        let mut lane = Router::new(1, template.response_profile, template.toolset);
        lane.limits = template.limits;
        lane.checkpoints_only = true;
        owners.push((i, lane, core::Core::new(None, tx.clone())?, rx));
        memory.push(tx);
    }
    let mode = template.mode;
    let dispatcher_config = template.dispatcher_config();
    let underlying_tools = template.classic_tools_schema();
    #[cfg(target_os = "macos")]
    let underlying_tools = {
        let mut tools = underlying_tools;
        crate::computer::enable(&dispatcher_config, &mut tools);
        tools
    };
    if mode == McpMode::Code
        && let Some(dir) = &dispatcher_config.workflow_store
    {
        // Validate Code Mode workflow store permissions before binding/ready.
        ensure_private_dir(dir)?;
    }
    let (listener, _lock) = bind(Path::new(path)).map_err(|e| e.to_string())?;
    let routes = Arc::new(Routes {
        brief_wait: template
            .limits
            .wait
            .clamp(Duration::from_millis(150), Duration::from_secs(30)),
        memory,
        projects,
        slots: Slots::default(),
        handshake: std::sync::Mutex::new(template),
        mode,
        dispatcher_config,
        underlying_tools,
    });
    let slots = routes.slots.clone();
    slots
        .lock()
        .unwrap()
        .resize_with(routes.projects.len(), Slot::default);
    for (index, router, core, rx) in owners.drain(1..) {
        let slots = slots.clone();
        std::thread::Builder::new()
            .name("cgrx-project".into())
            .spawn(move || {
                let _ = run(router, core, rx, slots, index);
            })
            .map_err(|e| e.to_string())?;
    }
    std::thread::spawn(move || {
        let slots = Arc::new(());
        for (id, stream) in (1..=u64::MAX).zip(listener.incoming()) {
            let Ok(stream) = stream else {
                break;
            };
            if Arc::strong_count(&slots) > 16 {
                continue;
            }
            let slot = slots.clone();
            let send = routes.clone();
            std::thread::spawn(move || {
                let _guard = slot;
                let _ = handle(stream, id, send);
            });
        }
        for (_, tx) in &routes.projects {
            let _ = tx.send(Event::Stopped);
        }
    });
    println!("ready");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let (index, router, core, rx) = owners.pop().unwrap();
    run(router, core, rx, slots, index)
}

fn run(
    mut router: Router,
    mut core: core::Core,
    rx: mpsc::Receiver<Event>,
    slots: Slots,
    index: usize,
) -> Result<(), String> {
    let started = Instant::now();
    let mut refreshed: Option<(Instant, Arc<PathBuf>, String)> = None;
    let publish = |router: &Router| {
        if !router.checkpoints_only {
            let mut table = slots.lock().unwrap();
            let slot = &mut table[index];
            slot.resident = router.entries.keys().next().cloned();
            slot.background = false;
        }
    };
    loop {
        router.reap_idle();
        publish(&router);
        let tick = (router.registered.is_some()
            && (!router.entries.is_empty()
                || router.recall_reader.is_some()
                || core.recoverable(&router)))
        .then_some(Duration::from_secs(5));
        let wait = idle_wait(&router)
            .into_iter()
            .chain(core.wait())
            .chain(tick)
            .min();
        let event = match wait {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        let brief = matches!(event, Ok(Event::Brief(..)));
        if !brief {
            refreshed = None;
        }
        match event {
            Ok(Event::Wake) => continue,
            Ok(event @ (Event::Frame(_) | Event::Brief(_, _))) => {
                let request = match event {
                    Event::Frame(request) => request,
                    Event::Brief(request, start) if start.send(()).is_ok() => request,
                    _ => continue,
                };
                router.client = request.client;
                // Only probes already waiting before a successful refresh may share
                // that snapshot. Dispatch each frame separately for validation and IDs.
                let start = Instant::now();
                let root = request.reservation.as_ref();
                let reuse = refreshed
                    .as_ref()
                    .is_some_and(|(cutoff, path, generation)| {
                        request.queued < *cutoff
                            && root == Some(path)
                            && router
                                .entries
                                .get(path.as_ref())
                                .is_some_and(|e| &e.incarnation == generation)
                    });
                let response = core.inspect(&request.line, &router).unwrap_or_else(|| {
                    router.dispatch_with_pin(&request.line, request.skip_refresh || reuse)
                });
                router.complete_response();
                if brief && !reuse {
                    refreshed = root.filter(|_| !request.skip_refresh).and_then(|path| {
                        let entry = router.entries.get(path.as_ref())?;
                        let reply: Value = serde_json::from_str(&response).ok()?;
                        let status = &reply["result"]["structuredContent"];
                        if !status.is_object() || reply["result"]["isError"] == true {
                            return None;
                        }
                        core.satisfy_initial_warmup(path, status);
                        Some((start, path.clone(), entry.incarnation.clone()))
                    });
                }
                publish(&router);
                drop(request.reservation);
                let _ = request.reply.send((response, router.last_index_open));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !router.checkpoints_only {
                    slots.lock().unwrap()[index].background = true;
                }
                if idle_wait(&router).is_some_and(|t| t.is_zero()) {
                    maintain(&mut router);
                } else if core.wait().is_some_and(|delay| delay.is_zero()) {
                    let last_use = slots.lock().unwrap().iter().filter_map(|s| s.used).max();
                    core.run_one(&mut router, started, last_use);
                } else {
                    router.reclaim_over_budget();
                    core.rewarm(&mut router);
                }
            }
            Ok(Event::Stopped) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("daemon listener stopped".into());
            }
        }
    }
}
