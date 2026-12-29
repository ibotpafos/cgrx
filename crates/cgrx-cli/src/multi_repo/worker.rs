//! Private stdio owner for a large single-slot graph. The router still owns
//! admission, repository identity and public handles.
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cgrx_mcp::{ResponseProfile, Server, Toolset};
use serde_json::Value;

use crate::{mcp_backend::RuntimeMcpBackend, open_managed_runtime};

pub(crate) const COMMAND: &str = "__repo-runtime";
const READY: &str = "ready";
pub(super) const SNAPSHOT: &str = "snapshot";
const BUSY: &str = "busy";
const TRIM: &str = "trim";
pub(super) const PINNED: &str = "pinned\t";

// Registered routers share a process and a single retention budget.
type Owners = std::collections::BTreeMap<u32, Option<Instant>>;
pub(super) fn owners() -> std::sync::MutexGuard<'static, Owners> {
    static OWNERS: std::sync::Mutex<Owners> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    OWNERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
const TRIMMED: &str = "trimmed";

/// Generous bound on one worker reply: first indexing of a huge repository
/// legitimately takes minutes, but an infinite hang must not wedge the
/// router (and its cross-process permit) forever.
const RESPONSE_DEADLINE: Duration = Duration::from_secs(1800);

pub(super) struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    receive: mpsc::Receiver<io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}

impl Worker {
    fn command(
        root: &Path,
        state: &Path,
        toolset: Toolset,
        profile: ResponseProfile,
    ) -> io::Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(COMMAND)
            .arg(root)
            .arg(state)
            .args([toolset.label(), profile.label()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // Freed allocator pages can outlive graph refresh and its pressure relief.
        #[cfg(target_os = "macos")]
        command.env("MallocSpaceEfficient", "1");
        Ok(command)
    }

    pub(super) fn start(
        root: &Path,
        state: &Path,
        toolset: Toolset,
        profile: ResponseProfile,
        registered: bool,
    ) -> Result<Self, String> {
        Self::spawn(
            Self::command(root, state, toolset, profile).map(|mut command| {
                if registered {
                    command.arg("registered");
                }
                command
            }),
        )
    }

    pub(super) fn start_snapshot(
        root: &Path,
        state: &Path,
        toolset: Toolset,
        profile: ResponseProfile,
    ) -> Result<Self, String> {
        Self::spawn(
            Self::command(root, state, toolset, profile).map(|mut command| {
                command.arg("memory-snapshot");
                command
            }),
        )
        .inspect(|worker| {
            owners().insert(worker.pid(), None);
        })
    }

    fn spawn(command: io::Result<Command>) -> Result<Self, String> {
        let mut child = command
            .map_err(|error| error.to_string())?
            .spawn()
            .map_err(|error| error.to_string())?;
        let stdout = child.stdout.take().expect("piped child output");
        let (send, receive) = mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let mut output = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                let result = match output.read_line(&mut line) {
                    Ok(0) => Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "repository worker exited",
                    )),
                    Ok(_) => Ok(line),
                    Err(error) => Err(error),
                };
                let exhausted = result.is_err();
                if send.send(result).is_err() || exhausted {
                    break;
                }
            }
        });
        let mut worker = Self {
            input: child.stdin.take(),
            receive,
            reader: Some(reader),
            child,
        };
        let ready = worker.read_line().map_err(|error| error.to_string())?;
        match ready.trim_end() {
            READY => {
                owners().insert(worker.pid(), Some(Instant::now()));
                Ok(worker)
            }
            BUSY => Err("store_busy: index publication in progress".to_owned()),
            _ => Err("repository worker did not open a graph".to_owned()),
        }
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn dispatch(&mut self, frame: &str) -> io::Result<(Value, bool)> {
        let input = self.input.as_mut().expect("live worker input");
        writeln!(input, "{frame}")?;
        input.flush()?;
        let line = self.read_line()?;
        let (released, response) = line
            .split_once('\t')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid worker reply"))?;
        let released = match released {
            "0" => false,
            "1" => true,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid worker release flag",
                ));
            }
        };
        Ok((serde_json::from_str(response)?, released))
    }

    pub(super) fn relieve(&mut self) -> io::Result<()> {
        let input = self.input.as_mut().expect("live worker input");
        writeln!(input, "{TRIM}")?;
        input.flush()?;
        if self.read_line()?.trim_end() != TRIMMED {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid worker trim reply",
            ));
        }
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<String> {
        match self.receive.recv_timeout(RESPONSE_DEADLINE) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Kill now: a late reply would desync every later dispatch.
                let _ = self.child.kill();
                Err(io::Error::other("repository worker did not respond"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "repository worker exited",
            )),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        owners().remove(&self.pid());
        drop(self.input.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        let (_, replacement) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.receive, replacement));
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

pub(super) fn preferred(state: &Path, memory_budget: u64) -> bool {
    // This hint only selects the allocation strategy. The owner always opens
    // and verifies the complete generation through the ordinary runtime.
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return false;
    }
    let store = state.join(".cgrx");
    let Some(pointer) = read_hint(&store.join("CURRENT"), 17) else {
        return false;
    };
    let Some(name) = std::str::from_utf8(&pointer)
        .ok()
        .and_then(|pointer| pointer.strip_suffix('\n'))
    else {
        return false;
    };
    if name.len() != 16 || !name.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Some(bytes) = read_hint(
        &store.join("generations").join(name).join("manifest.json"),
        64 * 1024,
    ) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    manifest["segments"].as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry["name"] == "nodes.seg"
                && entry["size"]
                    .as_u64()
                    .is_some_and(|size| size >= memory_budget / 2)
        })
    })
}

fn read_hint(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 <= limit).then_some(data)
}

pub(crate) fn serve(args: &[String]) -> Result<(), String> {
    if let [root, state, _, _, mode] = args
        && mode == "memory-snapshot"
    {
        return serve_snapshot(Path::new(root), Path::new(state));
    }
    let registered = args.len() == 5 && args[4] == "registered";
    let [root, state, toolset, profile] = (if registered { &args[..4] } else { args }) else {
        return Err("invalid repository worker arguments".to_owned());
    };
    let root = Path::new(root);
    let state = Path::new(state);
    let toolset: Toolset = toolset.parse()?;
    let profile: ResponseProfile = profile.parse()?;
    cgrx_store::configure_memory_model_worker(std::env::current_exe().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let mut stdout = io::stdout().lock();
    let mut runtime = match open_managed_runtime(root, state) {
        Ok(runtime) => runtime,
        Err(error) => {
            let reply = if error.starts_with("store_busy:") {
                BUSY
            } else {
                "unavailable"
            };
            writeln!(stdout, "{reply}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
            return Ok(());
        }
    };
    if registered {
        runtime.defer_similarity();
    }
    let mut server = Server::with_backend(RuntimeMcpBackend::managed(
        runtime,
        root.to_path_buf(),
        state.to_path_buf(),
    ))
    .with_toolset(toolset)
    .with_response_profile(profile);
    server.attach_memory_store(root);
    writeln!(stdout, "{READY}").map_err(|e| e.to_string())?;
    stdout.flush().map_err(|e| e.to_string())?;
    use std::sync::mpsc::RecvTimeoutError;
    let input = super::read_stdio_frames();
    loop {
        let line = match super::recv_stdio_frame(&input, server.maintenance_wait()) {
            Ok(Ok(line)) => line,
            // The router only sends well-formed frames itself; a junk frame
            // here is skipped so one bad write cannot kill the worker.
            Ok(Err(_)) => continue,
            Err(RecvTimeoutError::Timeout) => {
                server.maintain();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if line.trim_end() == TRIM {
            server.relieve_backend_memory();
            crate::resources::relieve();
            writeln!(stdout, "{TRIMMED}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
            continue;
        }
        server.set_skip_refresh(line.starts_with(PINNED));
        let response = server.dispatch_line(line.strip_prefix(PINNED).unwrap_or(&line));
        server.set_skip_refresh(false);
        let released = u8::from(cgrx_store::release_memory_model());
        writeln!(stdout, "{released}\t{response}").map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn serve_snapshot(root: &Path, state: &Path) -> Result<(), String> {
    let mut snapshots = cgrx_cli::MemorySnapshotReader::open(state).map_err(|e| e.to_string())?;
    let mut stdout = io::stdout().lock();
    let mut send = |line: &str| {
        writeln!(stdout, "{line}")
            .and_then(|()| stdout.flush())
            .map_err(|e| e.to_string())
    };
    send(READY)?;
    crate::resources::relieve();
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line != SNAPSHOT {
            return Err("expected snapshot request".to_owned());
        }
        let snapshot = match snapshots.refresh(root) {
            Ok(snapshot) => Some(snapshot),
            Err(error) if error.code() == "revision_changed" => None,
            Err(error) => return Err(error.to_string()),
        };
        let encoded = serde_json::to_string(&snapshot).map_err(|e| e.to_string())?;
        send(&format!("0\t{encoded}"))?;
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn isolated_graph_worker_requests_space_efficient_malloc_at_exec() {
        let command = Worker::command(
            Path::new("/repo"),
            Path::new("/state"),
            Toolset::Full,
            ResponseProfile::Full,
        )
        .unwrap();
        assert!(command.get_envs().any(|(key, value)| {
            key == "MallocSpaceEfficient" && value.is_some_and(|value| value == "1")
        }));
    }
}
