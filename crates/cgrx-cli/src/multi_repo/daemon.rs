//! One process, ordered dispatch within each registered worktree.
use super::{
    Router, advertised_tools_schema, code_mode_bridge, configured, idle_wait, maintain, read_frames,
};
use cgrx_code_mode::{
    DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome, ensure_private_dir,
};
use cgrx_mcp::{JsonRpcResponse, McpMode};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;
mod core;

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

struct Request {
    client: u64,
    line: String,
    skip_refresh: bool,
    reply: mpsc::SyncSender<String>,
}

enum Event {
    Frame(Request),
    Wake,
    Stopped,
}

struct Routes {
    projects: Vec<(Option<PathBuf>, mpsc::SyncSender<Event>)>,
    handshake: std::sync::Mutex<Router>,
    mode: McpMode,
    dispatcher_config: DispatcherConfig,
    underlying_tools: Vec<Value>,
}
impl Routes {
    fn call(&self, client: u64, line: String) -> Option<String> {
        let ask = |index: usize, line: String| {
            let (reply, rx) = mpsc::sync_channel(1);
            self.projects[index]
                .1
                .send(Event::Frame(Request {
                    client,
                    line,
                    skip_refresh: false,
                    reply,
                }))
                .ok()?;
            rx.recv().ok()
        };
        let Ok(request) = serde_json::from_str::<cgrx_mcp::JsonRpcRequest>(&line) else {
            return ask(0, line);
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
        if self.projects.len() == 1 {
            return ask(0, line);
        }
        if request.method == "cgrx/core" && request.jsonrpc == "2.0" && request.id.is_some() {
            let mut merged =
                serde_json::from_str::<serde_json::Value>(&ask(0, line.clone())?).ok()?;
            for index in 1..self.projects.len() {
                let mut part =
                    serde_json::from_str::<serde_json::Value>(&ask(index, line.clone())?).ok()?;
                let result = &mut merged["result"];
                result["projects"]
                    .as_array_mut()?
                    .append(part["result"]["projects"].as_array_mut()?);
                result["reclaimed"] =
                    json!(result["reclaimed"].as_u64()? + part["result"]["reclaimed"].as_u64()?);
            }
            return Some(merged.to_string());
        }
        let index = request
            .params
            .pointer("/arguments/repo")
            .and_then(|r| r.as_str())
            .map(Path::new)
            .filter(|p| p.is_absolute())
            .and_then(|p| p.canonicalize().ok())
            .and_then(|p| {
                self.projects
                    .iter()
                    .position(|(root, _)| root.as_ref() == Some(&p))
            })
            .unwrap_or(0);
        ask(index, line)
    }

    fn call_classic(&self, client: u64, line: String, skip_refresh: bool) -> Option<String> {
        let ask = |index: usize, line: String| {
            let (reply, rx) = mpsc::sync_channel(1);
            self.projects[index]
                .1
                .send(Event::Frame(Request {
                    client,
                    line,
                    skip_refresh,
                    reply,
                }))
                .ok()?;
            rx.recv().ok()
        };
        if self.projects.len() == 1 {
            return ask(0, line);
        }
        let index = serde_json::from_str::<cgrx_mcp::JsonRpcRequest>(&line)
            .ok()
            .and_then(|req| {
                req.params
                    .pointer("/arguments/repo")
                    .and_then(|r| r.as_str())
                    .map(Path::new)
                    .filter(|p| p.is_absolute())
                    .and_then(|p| p.canonicalize().ok())
                    .and_then(|p| {
                        self.projects
                            .iter()
                            .position(|(root, _)| root.as_ref() == Some(&p))
                    })
            })
            .unwrap_or(0);
        ask(index, line)
    }
}

struct DaemonClientDispatcher<'a> {
    client: u64,
    routes: &'a Routes,
    next_id: u64,
    #[cfg(target_os = "macos")]
    computer: &'a mut Vec<crate::computer::Computer>,
    #[cfg(target_os = "macos")]
    browser: &'a mut Option<crate::computer::Computer>,
}

impl ToolDispatcher for DaemonClientDispatcher<'_> {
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
            return crate::computer::dispatch(
                self.computer,
                &self.routes.dispatcher_config,
                arguments,
            );
        }
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": self.next_id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        });
        let reply = self
            .routes
            .call_classic(self.client, frame.to_string(), skip_refresh)
            .ok_or_else(|| ToolError {
                code: "cgrx.daemon_disconnected".to_owned(),
                message: "daemon project owner stopped responding".to_owned(),
                data: None,
            })?;
        code_mode_bridge::parse_classic_tool_response(&reply)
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
    let (registry, options) = core::arguments(args)?;
    let template = configured(&options, true)?;
    let roots = core::Core::roots(registry, &template)?;
    let mut projects = Vec::new();
    let mut owners = Vec::new();
    for i in 0..roots.len().max(1) {
        let root = roots.get(i).cloned();
        let capacity = if i == 0 {
            template.max_repos - roots.len().saturating_sub(1)
        } else {
            1
        };
        let mut router = Router::new(capacity, template.response_profile, template.toolset);
        router.limits = template.limits;
        router.registered = root.is_some();
        let (tx, rx) = mpsc::sync_channel(8);
        let core = core::Core::new(root.clone(), tx.clone())?;
        projects.push((root, tx));
        owners.push((router, core, rx));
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
        projects,
        handshake: std::sync::Mutex::new(template),
        mode,
        dispatcher_config,
        underlying_tools,
    });
    for (router, core, rx) in owners.drain(1..) {
        std::thread::Builder::new()
            .name("cgrx-project".into())
            .spawn(move || {
                let _ = run(router, core, rx);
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
    let (router, core, rx) = owners.pop().unwrap();
    run(router, core, rx)
}

fn run(mut router: Router, mut core: core::Core, rx: mpsc::Receiver<Event>) -> Result<(), String> {
    loop {
        router.reap_idle();
        let wait = idle_wait(&router).into_iter().chain(core.wait()).min();
        let event = match wait {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match event {
            Ok(Event::Wake) => continue,
            Ok(Event::Frame(request)) => {
                router.client = request.client;
                let response = core.inspect(&request.line, &router).unwrap_or_else(|| {
                    router.dispatch_with_pin(&request.line, request.skip_refresh)
                });
                router.complete_response();
                let _ = request.reply.send(response);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if idle_wait(&router).is_some_and(|t| t.is_zero()) {
                    maintain(&mut router);
                } else {
                    core.run_one(&mut router);
                }
            }
            Ok(Event::Stopped) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("daemon listener stopped".into());
            }
        }
    }
}
