use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let mut sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = loop {
            let candidate = std::env::temp_dir().join(format!(
                "cgrx-cli-lifecycle-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    sequence = sequence.checked_add(1).expect("fixture sequence available");
                }
                Err(error) => panic!("create fixture root: {error}"),
            }
        };
        git(&path, &["init", "-q"]);
        git(&path, &["config", "user.name", "CGRX Test"]);
        git(&path, &["config", "user.email", "test@example.invalid"]);
        git(&path, &["branch", "-m", "alpha"]);
        fs::write(path.join("main.rs"), "pub fn original_target() {}\n")
            .expect("write original source");
        git(&path, &["add", "main.rs"]);
        git(&path, &["commit", "-qm", "original"]);
        Self(path.canonicalize().expect("canonical fixture root"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const DEADLINE: Duration = Duration::from_secs(60);
const FRAME_LIMIT: usize = 64 * 1024;
const OUTPUT_LIMIT: usize = 1024 * 1024;

enum Event {
    Line(Vec<u8>),
    End,
    Error,
}

// Readers have bounded queues and byte budgets. The controlling thread never
// blocks on pipe I/O: both writes and reads have a shared request deadline.
struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    receiver: Option<mpsc::Receiver<Event>>,
    workers: Vec<JoinHandle<()>>,
}

impl Process {
    fn spawn(command: &mut Command) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Never leave an unread stderr pipe or expose arbitrary child text.
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lifecycle process");
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().expect("stdout pipe");
        let (sender, receiver) = mpsc::sync_channel(2);
        let reader = thread::spawn(move || {
            let mut line = Vec::new();
            let mut bytes = [0; 4096];
            let mut total = 0;
            loop {
                let count = match stdout.read(&mut bytes) {
                    Ok(0) => {
                        let _ = sender.send(if line.is_empty() {
                            Event::End
                        } else {
                            Event::Error
                        });
                        return;
                    }
                    Ok(count) => count,
                    Err(_) => {
                        let _ = sender.send(Event::Error);
                        return;
                    }
                };
                total += count;
                if total > OUTPUT_LIMIT {
                    let _ = sender.send(Event::Error);
                    return;
                }
                for byte in &bytes[..count] {
                    if *byte == b'\n' {
                        if sender.send(Event::Line(std::mem::take(&mut line))).is_err() {
                            return;
                        }
                    } else {
                        line.push(*byte);
                        if line.len() > FRAME_LIMIT {
                            let _ = sender.send(Event::Error);
                            return;
                        }
                    }
                }
            }
        });
        Self {
            child,
            stdin,
            receiver: Some(receiver),
            workers: vec![reader],
        }
    }

    fn receive(&self, deadline: Instant) -> Result<Event, &'static str> {
        self.receiver
            .as_ref()
            .ok_or("receiver closed")?
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "response deadline or closed pipe")
    }

    fn write(&mut self, bytes: Vec<u8>, deadline: Instant) -> Result<(), &'static str> {
        if bytes.len() > FRAME_LIMIT {
            return Err("request budget");
        }
        let mut stdin = self.stdin.take().ok_or("stdin closed")?;
        let (sender, receiver) = mpsc::sync_channel(1);
        self.workers.push(thread::spawn(move || {
            let result = stdin.write_all(&bytes).and_then(|()| stdin.flush());
            let _ = sender.send((stdin, result.is_ok()));
        }));
        let (stdin, ok) = receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "write deadline")?;
        self.stdin = Some(stdin);
        if ok { Ok(()) } else { Err("write failed") }
    }

    fn wait_exit(&mut self, deadline: Instant) -> Result<(), &'static str> {
        loop {
            if let Some(status) = self.child.try_wait().map_err(|_| "wait failed")? {
                return if status.success() {
                    Ok(())
                } else {
                    Err("process failed")
                };
            }
            if Instant::now() >= deadline {
                return Err("exit deadline");
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn finish(&mut self, deadline: Instant) -> Result<(), &'static str> {
        self.stdin.take();
        match self.receive(deadline)? {
            Event::End => self.wait_exit(deadline),
            _ => Err("unexpected trailing output"),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stdin.take();
        self.receiver.take(); // release reader blocked on a full queue
        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            // Only the process group created above, never the test runner's group.
            unsafe {
                kill(-(self.child.id() as i32), 9);
            }
        }
        let _ = self.child.kill();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut reaped = false;
        while Instant::now() < deadline {
            reaped = self.child.try_wait().ok().flatten().is_some();
            if reaped && self.workers.iter().all(JoinHandle::is_finished) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let finished = self.workers.iter().all(JoinHandle::is_finished);
        for worker in self.workers.drain(..) {
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
        assert!(
            thread::panicking() || (reaped && finished),
            "bounded process cleanup incomplete"
        );
    }
}

fn git_output(root: &Path, args: &[&str]) -> String {
    let mut process = Process::spawn(Command::new("git").args(args).current_dir(root));
    process.stdin.take();
    let deadline = Instant::now() + DEADLINE;
    let mut result = Vec::new();
    loop {
        match process.receive(deadline).expect("bounded git response") {
            Event::Line(line) => {
                result.extend(line);
                result.push(b'\n');
            }
            Event::End => break,
            Event::Error => panic!("git output budget or I/O failure"),
        }
    }
    process.wait_exit(deadline).expect("bounded git exit");
    String::from_utf8(result).expect("Git UTF-8 output")
}

fn git(root: &Path, args: &[&str]) {
    git_output(root, args);
}

struct Mcp {
    process: Process,
    next_id: u64,
}

impl Mcp {
    #[cfg(unix)]
    fn mock(script: &str) -> Self {
        // A response fixture must consume a complete request before exiting.
        // Otherwise it races the writer thread and may report BrokenPipe,
        // masking a response-validation failure or failing a positive control.
        let script = format!("IFS= read -r request || exit 1; {script}");
        Self {
            process: Process::spawn(Command::new("/bin/sh").args(["-c", &script])),
            next_id: 1,
        }
    }

    fn start(cwd: &Path) -> Self {
        Self::start_with_options(cwd, "full", None)
    }

    fn start_with_options(cwd: &Path, profile: &str, usage_log: Option<&Path>) -> Self {
        Self::start_with_poll(cwd, profile, usage_log, None)
    }

    fn start_with_poll(
        cwd: &Path,
        profile: &str,
        usage_log: Option<&Path>,
        poll: Option<u64>,
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cgrx"));
        if let Some(ms) = poll {
            command.env("CGRX_QUALITY_POLL_MS", ms.to_string());
        }
        command
            .args([
                "serve",
                "--multi-repo",
                "--mode",
                "classic",
                "--toolset",
                "full",
            ])
            .env("CGRX_RESPONSE_PROFILE", profile)
            .env_remove("CGRX_TOOLSET")
            .current_dir(cwd);
        if let Some(path) = usage_log {
            command.env("CGRX_USAGE_LOG", path);
        } else {
            command.env_remove("CGRX_USAGE_LOG");
        }
        let mut mcp = Self {
            process: Process::spawn(&mut command),
            next_id: 1,
        };
        let initialized = mcp.request(
            "initialize",
            json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"lifecycle-test","version":"1"}}),
        );
        assert_eq!(initialized["result"]["serverInfo"]["name"], "cgrx");
        assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
        mcp.process
            .write(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n".to_vec(),
                Instant::now() + DEADLINE,
            )
            .expect("initialized notification");
        mcp
    }

    fn try_request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, &'static str> {
        let id = self.next_id;
        self.next_id += 1;
        let deadline = Instant::now() + timeout;
        let input = format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        );
        self.process.write(input.into_bytes(), deadline)?;
        let line = match self.process.receive(deadline)? {
            Event::Line(line) => line,
            _ => return Err("missing/budgeted response"),
        };
        let response: Value = serde_json::from_slice(&line).map_err(|_| "invalid JSON response")?;
        if response["jsonrpc"] != "2.0"
            || response["id"].as_u64() != Some(id)
            || response.get("result").is_some() == response.get("error").is_some()
        {
            return Err("invalid RPC envelope");
        }
        Ok(response)
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.try_request(method, params, DEADLINE)
            .expect("bounded JSON-RPC request")
    }

    fn status(&mut self, repo: &Path) -> Value {
        self.request(
            "tools/call",
            json!({"name":"status","arguments":{"repo":repo,"paths_or_scope":[]}}),
        )
    }
}

fn snapshot(response: &Value) -> Value {
    assert_eq!(response["jsonrpc"], "2.0");
    assert!(response.get("error").is_none());
    let result = &response["result"];
    assert!(result.is_object() && result.get("isError").is_none_or(|v| v == false));
    let status = &result["structuredContent"];
    assert!(matches!(
        status["freshness"].as_str(),
        Some("WATCHED" | "PINNED")
    ));
    assert!(
        status["repo"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_absolute())
    );
    let snapshot = &status["snapshot"];
    let revision = snapshot["repo_revision"].as_str().expect("revision string");
    assert!(matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(snapshot["graph_generation"].as_u64().is_some());
    snapshot.clone()
}

fn status_outcome(response: &Value, repo: &Path, revision: &str) -> bool {
    assert_eq!(response["jsonrpc"], "2.0");
    if let Some(error) = response.get("error") {
        assert!(response.get("result").is_none() && error["code"].as_i64().is_some());
        assert!(
            matches!(
                error["data"]["code"].as_str(),
                Some("store_busy" | "cgrx.store_busy")
            ),
            "only typed writer contention is retryable"
        );
        false
    } else {
        assert_eq!(
            response["result"]["structuredContent"]["repo"],
            repo.to_string_lossy().as_ref()
        );
        assert_eq!(snapshot(response)["repo_revision"], revision);
        true
    }
}

fn one_shot_status(repo: &Path) -> Value {
    let mut mcp = Mcp::start(repo);
    let response = mcp.status(repo);
    mcp.process
        .finish(Instant::now() + DEADLINE)
        .expect("bounded MCP exit");
    response
}

#[test]
fn actual_mcp_selects_same_file_definitions_in_both_profiles_and_omits_refs_from_usage_logs() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use cgrx_core::Hash32;

    let legacy_reference = |reference: &str| {
        let digest: [u8; 32] = URL_SAFE_NO_PAD
            .decode(reference.strip_prefix("cgrxs2.").unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        format!(
            "cgrxs1.{}",
            serde_json::to_value(Hash32(digest))
                .unwrap()
                .as_str()
                .unwrap()
        )
    };
    let fixture = Fixture::new();
    let marker = "SELECTOR_SOURCE_PRIVATE_8f4c";
    let source = format!(
        "package example\ntype A struct{{}}\ntype B struct{{}}\nfunc (a *A) Run() int {{ /* {marker} */ return 1 }}\nfunc (b *B) Run() int {{ /* {marker} */ return 2 }}\nfunc (a *A) CallerA() int {{ return a.Run() }}\nfunc (b *B) CallerB() int {{ return b.Run() }}\n"
    );
    fs::write(fixture.path().join("main.go"), &source).unwrap();
    git(fixture.path(), &["add", "main.go"]);
    git(fixture.path(), &["commit", "-qm", "duplicate methods"]);
    let other_fixture = Fixture::new();
    let other = other_fixture.path();
    git(
        other,
        &["fetch", "-q", fixture.path().to_str().unwrap(), "HEAD"],
    );
    git(other, &["reset", "--hard", "-q", "FETCH_HEAD"]);
    assert_eq!(
        git_output(fixture.path(), &["rev-parse", "HEAD"]),
        git_output(other, &["rev-parse", "HEAD"])
    );
    let read = |response: Value| -> Value {
        assert!(
            response.get("error").is_none(),
            "typed MCP failure: {}",
            response["error"]["data"]["code"]
        );
        if let Some(structured) = response["result"].get("structuredContent") {
            return structured.clone();
        }
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let call = |mcp: &mut Mcp, tool: &str, arguments: Value| {
        mcp.request("tools/call", json!({"name":tool,"arguments":arguments}))
    };
    for profile in ["full", "token-efficient"] {
        // Restore the fixture between profiles so both start from the same source.
        fs::write(fixture.path().join("main.go"), &source).unwrap();
        let log = fixture
            .path()
            .join(".git")
            .join(format!("usage-{profile}.ndjson"));
        let mut mcp = Mcp::start_with_options(fixture.path(), profile, Some(&log));
        let status = mcp.status(fixture.path());
        if profile == "full" {
            snapshot(&status);
        } else {
            assert!(read(status)["at"].is_string());
        }
        let tools = mcp.request("tools/list", json!({}));
        for name in ["get_code_snippet", "trace_path", "find_usages"] {
            let tool = tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            assert_eq!(
                tool["inputSchema"]["properties"]["symbol_ref"]["type"],
                "string"
            );
            assert!(
                tool["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("repo"))
            );
        }
        let searched = read(call(
            &mut mcp,
            "search_graph",
            json!({"repo":fixture.path(),"query":marker,"include_body":true,"limit":10}),
        ));
        let methods: Vec<Value> = if profile == "full" {
            searched["matches"].as_array().unwrap().clone()
        } else {
            searched["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    searched["cols"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .zip(row.as_array().unwrap())
                        .map(|(key, value)| (key.as_str().unwrap().to_owned(), value.clone()))
                        .collect::<serde_json::Map<_, _>>()
                        .into()
                })
                .collect()
        };
        assert_eq!(methods.len(), 2);
        let outline = read(call(
            &mut mcp,
            "get_outline",
            json!({"repo":fixture.path(),"path":"main.go"}),
        ));
        for (method, caller, value) in [(&methods[0], "CallerA", 1), (&methods[1], "CallerB", 2)] {
            let reference = method["symbol_ref"].as_str().unwrap();
            assert!(outline.to_string().contains(reference));
            let legacy = legacy_reference(reference);
            for requested_reference in [reference, legacy.as_str()] {
                for tool in ["get_code_snippet", "trace_path", "find_usages"] {
                    let mut arguments = json!({"repo":fixture.path(),"symbol":"Run","path":"main.go","symbol_ref":requested_reference});
                    if tool == "trace_path" {
                        arguments["direction"] = json!("callers");
                    }
                    let result = read(call(&mut mcp, tool, arguments.clone()));
                    match tool {
                        "get_code_snippet" => {
                            assert_eq!(result["symbol_ref"], reference);
                            assert!(
                                result["source"]
                                    .as_str()
                                    .unwrap()
                                    .contains(&format!("return {value}"))
                            );
                        }
                        "trace_path" => {
                            assert_eq!(result["root"]["symbol_ref"], reference);
                            assert!(result.to_string().contains(caller));
                        }
                        _ => {
                            assert_eq!(result["target"]["symbol_ref"], reference);
                            assert!(result.to_string().contains(caller));
                        }
                    }
                    arguments.as_object_mut().unwrap().remove("symbol_ref");
                    assert_eq!(
                        call(&mut mcp, tool, arguments.clone())["error"]["data"]["code"],
                        "cgrx.ambiguous_symbol"
                    );
                    arguments["symbol_ref"] = json!(requested_reference);
                    arguments["repo"] = json!(other);
                    assert_eq!(
                        call(&mut mcp, tool, arguments)["error"]["data"]["code"],
                        "cgrx.symbol_ref_not_found"
                    );
                }
            }
        }
        let old_ref = methods[0]["symbol_ref"].as_str().unwrap();
        let old_legacy = legacy_reference(old_ref);
        fs::write(
            fixture.path().join("main.go"),
            format!("{source}// snapshot changed\n"),
        )
        .unwrap();
        for expired in [old_ref, old_legacy.as_str()] {
            for tool in ["get_code_snippet", "trace_path", "find_usages"] {
                assert_eq!(
                    call(
                        &mut mcp,
                        tool,
                        json!({"repo":fixture.path(),"symbol":"Run","path":"main.go","symbol_ref":expired})
                    )["error"]["data"]["code"],
                    "cgrx.symbol_ref_not_found"
                );
            }
        }
        mcp.process.finish(Instant::now() + DEADLINE).unwrap();
        let logged = fs::read_to_string(&log).unwrap();
        assert!(!logged.contains(marker));
        assert!(!logged.contains("cgrxs1."));
        assert!(!logged.contains("cgrxs2."));
        assert!(!logged.contains("\"symbol_ref\""));
        assert!(!logged.contains("return 1"));
        for event in logged
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
        {
            assert!(event.get("arguments").is_none());
            assert!(event.get("source").is_none());
        }
    }
}

#[test]
fn actual_binary_survives_branch_rename_switch_file_rename_and_restart() {
    let fixture = Fixture::new();
    let mut mcp = Mcp::start(fixture.path());
    let original = snapshot(&mcp.status(fixture.path()));

    git(fixture.path(), &["branch", "-m", "renamed"]);
    assert_eq!(snapshot(&mcp.status(fixture.path())), original);

    git(fixture.path(), &["branch", "previous"]);
    git(fixture.path(), &["mv", "main.rs", "renamed.rs"]);
    fs::write(
        fixture.path().join("renamed.rs"),
        "pub fn renamed_target() {}\n",
    )
    .expect("write renamed source");
    git(fixture.path(), &["add", "."]);
    git(
        fixture.path(),
        &["commit", "-qm", "rename source and target"],
    );
    let renamed = snapshot(&mcp.status(fixture.path()));
    assert_ne!(renamed["repo_revision"], original["repo_revision"]);

    git(fixture.path(), &["checkout", "-q", "previous"]);
    assert_eq!(snapshot(&mcp.status(fixture.path())), original);
    drop(mcp);

    let restarted = one_shot_status(fixture.path());
    assert_eq!(snapshot(&restarted), original);
}

#[test]
fn concurrent_fresh_processes_never_report_immutable_generation_collision() {
    let fixture = Fixture::new();
    snapshot(&one_shot_status(fixture.path()));
    fs::write(fixture.path().join("main.rs"), "pub fn next_target() {}\n")
        .expect("write next source");
    git(fixture.path(), &["add", "main.rs"]);
    git(fixture.path(), &["commit", "-qm", "next"]);

    let root = Arc::new(fixture.path().to_path_buf());
    let barrier = Arc::new(Barrier::new(7));
    let threads: Vec<_> = (0..6)
        .map(|_| {
            let root = Arc::clone(&root);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                one_shot_status(&root)
            })
        })
        .collect();
    barrier.wait();

    let expected_revision = git_output(fixture.path(), &["rev-parse", "HEAD"]);
    for thread in threads {
        let response = thread.join().expect("bounded status thread");
        assert!(
            !response
                .to_string()
                .contains("generation is immutable and already exists")
        );
        status_outcome(&response, fixture.path(), expected_revision.trim());
    }

    let settled = one_shot_status(fixture.path());
    assert!(status_outcome(
        &settled,
        fixture.path(),
        expected_revision.trim()
    ));
}

#[test]
fn malformed_lifecycle_snapshots_are_rejected() {
    for response in [
        json!({"jsonrpc":"2.0","id":2,"result":{}}),
        json!({"jsonrpc":"2.0","id":2,"result":{"isError":true,"structuredContent":{"snapshot":{}}}}),
        json!({"jsonrpc":"wrong","id":2,"result":{"structuredContent":{"snapshot":{}}}}),
    ] {
        assert!(std::panic::catch_unwind(|| snapshot(&response)).is_err());
    }
}

#[test]
fn every_contender_requires_a_current_typed_outcome() {
    let repo = Path::new("/fixture");
    let revision = "a".repeat(40);
    let valid = json!({"jsonrpc":"2.0","id":2,"result":{"structuredContent":{
        "repo":"/fixture","freshness":"WATCHED",
        "snapshot":{"repo_revision":revision,"graph_generation":7}}}});
    assert!(status_outcome(&valid, repo, &revision));
    let busy =
        json!({"jsonrpc":"2.0","id":2,"error":{"code":-32602,"data":{"code":"cgrx.store_busy"}}});
    assert!(!status_outcome(&busy, repo, &revision));
    let mut stale = valid.clone();
    stale["result"]["structuredContent"]["snapshot"]["repo_revision"] = json!("b".repeat(40));
    let mut wrong_repo = valid.clone();
    wrong_repo["result"]["structuredContent"]["repo"] = json!("/other");
    let mut tool_error = valid.clone();
    tool_error["result"]["isError"] = json!(true);
    let mut unknown = busy.clone();
    unknown["error"]["data"]["code"] = json!("cgrx.repository_unavailable");
    for bad in [
        stale,
        wrong_repo,
        tool_error,
        unknown,
        json!({"jsonrpc":"2.0","id":2,"result":{}}),
    ] {
        assert!(std::panic::catch_unwind(|| status_outcome(&bad, repo, &revision)).is_err());
    }
}

#[cfg(unix)]
#[test]
fn subprocess_read_write_deadlines_reap_the_process() {
    for params in [json!({}), json!({"body":"x".repeat(FRAME_LIMIT - 500)})] {
        let started = Instant::now();
        let mut mcp = Mcp {
            process: Process::spawn(Command::new("/bin/sh").args(["-c", "sleep 30 & wait"])),
            next_id: 1,
        };
        assert!(
            mcp.try_request("mock", params, Duration::from_millis(50))
                .is_err()
        );
        let pid = mcp.process.child.id();
        drop(mcp);
        assert!(started.elapsed() < Duration::from_secs(3));
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        assert_eq!(unsafe { kill(pid as i32, 0) }, -1, "mock parent was reaped");
    }
}

#[cfg(unix)]
#[test]
fn oversized_frames_wrong_ids_and_stderr_are_bounded() {
    for (script, expected) in [
        ("head -c 70000 /dev/zero", "missing/budgeted response"),
        (
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{}}'",
            "invalid RPC envelope",
        ),
    ] {
        let mut mcp = Mcp::mock(script);
        assert_eq!(
            mcp.try_request("mock", json!({}), Duration::from_secs(2)),
            Err(expected),
            "the response guard must fail, not the request write"
        );
    }
    let mut mcp = Mcp::mock(
        "head -c 2000000 /dev/zero >&2; printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}'",
    );
    mcp.try_request("mock", json!({}), Duration::from_secs(2))
        .expect("a complete request followed by noisy stderr must still receive its response");
    mcp.process
        .finish(Instant::now() + Duration::from_secs(2))
        .unwrap();
}

#[cfg(unix)]
#[test]
fn mock_responses_follow_complete_requests_under_parallel_load() {
    let start = Barrier::new(4);
    thread::scope(|scope| {
        for worker in 0..4 {
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for iteration in 0..8 {
                    let params = if (worker + iteration) % 2 == 0 {
                        json!({})
                    } else {
                        json!({"body":"x".repeat(FRAME_LIMIT - 500)})
                    };
                    let mut mcp =
                        Mcp::mock("printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}'");
                    let response = mcp
                        .try_request("mock", params, Duration::from_secs(2))
                        .expect("mock must consume the request even across multiple pipe writes");
                    assert_eq!(response, json!({"jsonrpc":"2.0","id":1,"result":{}}));
                    mcp.process
                        .finish(Instant::now() + Duration::from_secs(2))
                        .unwrap();
                }
            });
        }
    });
}

#[test]
fn graph_request_wakes_quality_before_next_idle_poll() {
    let repo = Fixture::new();
    let mut mcp = Mcp::start_with_poll(repo.path(), "full", None, Some(60000));
    let initial = mcp.request(
        "tools/call",
        json!({"name":"get_quality_index_status","arguments":{"repo":repo.path()}}),
    );
    let report_path = repo
        .path()
        .join(".git/cgrx/managed/quality-worker-status.json");
    let ready = |expected: &Value| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(bytes) = fs::read(&report_path)
                && let Ok(report) = serde_json::from_slice::<Value>(&bytes)
                && report["phase"] == "ready"
                && report["snapshot"] == *expected
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no background report for {expected}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    };
    ready(&initial["result"]["structuredContent"]["requested_snapshot"]);
    let search = |mcp: &mut Mcp| {
        mcp.request(
            "tools/call",
            json!({"name":"search_graph","arguments":{"repo":repo.path(),"query":"target"}}),
        )
    };
    let before = search(&mut mcp);
    let repeated = search(&mut mcp);
    assert_eq!(before["result"], repeated["result"]);
    fs::write(repo.path().join("main.rs"), "pub fn edited_target() {}\n").unwrap();
    let changed = search(&mut mcp);
    let page = &changed["result"]["structuredContent"];
    assert_eq!(page["matches"][0]["symbol"], "edited_target", "{changed}");
    ready(&page["snapshot"]);
}

#[test]
fn task_context_indexes_russian_terms_across_scopes_and_refreshes() {
    let repo = Fixture::new();
    let root = repo.path();
    fs::write(
        root.join("inbox.ts"),
        "export function unreadNotificationCount() { return 1; }",
    )
    .unwrap();
    fs::write(
        root.join("history.ts"),
        "export function notificationHistory() { return 2; }",
    )
    .unwrap();
    fs::write(
        root.join("misc.ts"),
        "export function probe() { return 'oranges bicycles'; }",
    )
    .unwrap();
    let mut mcp = Mcp::start(root);
    let mut ask = |task: &str, paths: Value| {
        let response = mcp.request(
            "tools/call",
            json!({"name":"prepare_task_context",
            "arguments":{"repo":root,"task":task,"paths":paths,"include_memory":false}}),
        );
        response["result"]["structuredContent"]["definitions"].clone()
    };
    let task = "Счётчик непрочитанных уведомлений";
    assert_eq!(
        ask(task, json!(["history.ts"]))[0]["symbol"],
        "notificationHistory"
    );
    assert_eq!(ask(task, json!([]))[0]["symbol"], "unreadNotificationCount");
    assert_eq!(ask("oranges bicycles", json!([]))[0]["symbol"], "probe");
    fs::write(
        root.join("misc.ts"),
        "export function probe() { return 'planets comets'; }",
    )
    .unwrap();
    fs::remove_file(root.join("inbox.ts")).unwrap();
    assert_eq!(ask("oranges bicycles", json!([])), json!([]));
    assert_eq!(ask("planets comets", json!([]))[0]["symbol"], "probe");
    assert_eq!(ask(task, json!([]))[0]["symbol"], "notificationHistory");
}

#[test]
fn task_context_reserves_dependency_space_for_later_definitions() {
    let repo = Fixture::new();
    let root = repo.path();
    fs::write(
        root.join("main.rs"),
        "fn a() {} fn b() {} fn c() {} fn d() {} fn e() {} fn f() {} fn last() {}
        fn first_operation() { a(); b(); c(); d(); e(); f(); }
        fn second_job() { last(); }",
    )
    .unwrap();
    let mut mcp = Mcp::start(root);
    let reply=mcp.request("tools/call",json!({"name":"prepare_task_context",
        "arguments":{"repo":root,"task":"first_operation second_job","include_memory":false,"budget":8000}}));
    let packet = &reply["result"]["structuredContent"];
    let deps = packet["dependencies"].as_array().unwrap();
    assert_eq!(deps.len(), 6);
    assert!(
        deps.iter()
            .any(|r| r["definition"] == 1 && r["symbol"] == "last"),
        "{packet}"
    );
    assert_eq!(packet["truncated"], true);
}

#[test]
fn task_context_ranks_combined_terms_and_keeps_file_hints_scoped() {
    let repo = Fixture::new();
    let root = repo.path();
    fs::write(
        root.join("noise.ts"),
        "function payment() {}\nfunction show() {}\nfunction hosting() {}",
    )
    .unwrap();
    fs::write(
        root.join("billing.ts"),
        "export function hostingPaymentStatus() { return 'deadline'; }",
    )
    .unwrap();
    fs::write(
        root.join("billing.test.ts"),
        "it('shows deadline', () => {});",
    )
    .unwrap();
    let mut mcp = Mcp::start(root);
    let mut ask = |task: &str, paths: Value| {
        let response = mcp.request(
            "tools/call",
            json!({"name":"prepare_task_context",
            "arguments":{"repo":root,"task":task,"paths":paths,"include_memory":false}}),
        );
        response["result"]["structuredContent"].clone()
    };
    let first = ask("Show hosting payment deadlines", json!([]));
    assert_eq!(
        first["definitions"][0]["symbol"], "hostingPaymentStatus",
        "{first}"
    );
    assert_eq!(first["test_hints"][0]["path"], "billing.test.ts");
    assert_eq!(first["tests"], json!([]));
    let scoped = ask("Show hosting payment deadlines", json!(["billing.ts"]));
    assert_eq!(scoped["test_hints"], json!([]));
    assert_eq!(
        ask("payment", json!([]))["definitions"][0]["symbol"],
        "payment"
    );
}

#[test]
fn task_context_returns_dependencies_tests_and_live_code_in_one_call() {
    let repo = Fixture::new();
    let root = repo.path();
    let source =
        "fn helper() {}\nfn original_target() { helper(); }\nfn caller() { original_target(); }\n";
    fs::write(root.join("main.rs"), source).unwrap();
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/check.rs"),
        "fn test_original_target() { original_target(); }",
    )
    .unwrap();
    let mut mcp = Mcp::start(root);
    let mut ask = |budget| {
        let response = mcp.request("tools/call",json!({"name":"prepare_task_context",
            "arguments":{"repo":root,"task":"inspect original_target","include_memory":false,"budget":budget}}));
        assert!(response.get("error").is_none(), "{response}");
        response["result"]["structuredContent"].clone()
    };
    let first = ask(2000);
    assert_eq!(first["definitions"][0]["symbol"], "original_target");
    assert_eq!(first["dependencies"][0]["symbol"], "helper");
    assert_eq!(first["callers"][0]["symbol"], "caller");
    assert!(
        first["callers"][0]["excerpt"]
            .as_str()
            .unwrap_or_default()
            .contains("original_target()")
    );
    assert_eq!(first["tests"][0]["symbol"], "test_original_target");
    assert_eq!(first["memory_status"], "disabled");
    fs::write(
        root.join("main.rs"),
        source.replace("helper();", &"let x = 1; ".repeat(500)),
    )
    .unwrap();
    let next = ask(512);
    assert_ne!(first["snapshot"], next["snapshot"]);
    assert_eq!(next["truncated"], true);
    assert!(
        next["definitions"][0]["source"]
            .as_str()
            .unwrap()
            .contains("let x")
    );
    assert!(next["dependencies"].as_array().unwrap().is_empty());
    assert!(
        cgrx_capsule::Tokenizer::o200k_base()
            .unwrap()
            .count(&next.to_string())
            <= 512
    );
    for budget in [512, 2000] {
        let response = mcp.request("tools/call",json!({"name":"prepare_change_plan",
            "arguments":{"repo":root,"task":"inspect original_target","include_memory":false,"budget":budget}}));
        let plan = &response["result"]["structuredContent"];
        assert_eq!(plan["snapshot"], next["snapshot"], "{response}");
        assert_eq!(plan["candidates"][0]["symbol"], "original_target");
        assert!(
            cgrx_capsule::Tokenizer::o200k_base()
                .unwrap()
                .count(&plan.to_string())
                <= budget
        );
        if budget == 2000 {
            let steps = plan["candidates"][0]["steps"].as_array().unwrap();
            assert!(
                steps
                    .iter()
                    .any(|s| s["action"] == "run_test" && s["symbol"] == "test_original_target")
            );
            assert!(!steps.iter().any(|s| s["action"] == "review_dependency"));
        }
    }
}

#[test]
fn status_preserves_full_counts_and_scoped_samples_across_refreshes() {
    let repo = Fixture::new();
    let root = repo.path();
    for i in 0..12 {
        fs::write(root.join(format!("extra{i:02}.txt")), "excluded").unwrap();
    }
    let mut mcp = Mcp::start(root);
    let initial = mcp.status(root);
    let result = &initial["result"]["structuredContent"];
    assert_eq!(result["coverage_gaps"].as_array().unwrap().len(), 8);
    assert_eq!(result["coverage_gaps_truncated"], true);
    let count = result["coverage_gap_count"].as_u64().unwrap();
    assert!(count >= 12);
    let default = mcp.request(
        "tools/call",
        json!({"name":"status","arguments":{"repo":root}}),
    );
    let all = &default["result"]["structuredContent"];
    for field in [
        "coverage",
        "coverage_summary",
        "coverage_gap_count",
        "coverage_gaps",
    ] {
        assert_eq!(all[field], result[field]);
    }
    let excluded = mcp.request(
        "tools/call",
        json!({"name":"status","arguments":{"repo":root,
            "paths_or_scope":{"include":["**/*"],"exclude":["extra11.txt"]}}}),
    );
    assert_eq!(
        excluded["result"]["structuredContent"]["coverage_gap_count"],
        count - 1
    );
    let scoped = mcp.request(
        "tools/call",
        json!({"name":"status","arguments":{"repo":root,"paths_or_scope":["extra11.txt"]}}),
    );
    let single = &scoped["result"]["structuredContent"];
    assert_eq!(single["coverage_gap_count"], 1);
    assert_eq!(single["coverage_gaps"][0]["path"], "extra11.txt");
    fs::remove_file(root.join("extra11.txt")).unwrap();
    let next = mcp.status(root);
    assert_eq!(
        next["result"]["structuredContent"]["coverage_gap_count"],
        count - 1
    );
}

#[test]
fn status_only_defers_quality_worker_until_requested() {
    let repo = Fixture::new();
    let mut mcp = Mcp::start(repo.path());
    assert!(mcp.status(repo.path()).get("result").is_some());
    let lease = repo.path().join(".git/cgrx/managed/quality-worker.lease");
    thread::sleep(Duration::from_millis(300));
    assert!(
        !lease.exists(),
        "status started a background quality worker"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let initial = loop {
        let response = mcp.request(
            "tools/call",
            json!({
                "name":"get_quality_index_status","arguments":{"repo":repo.path()}
            }),
        );
        assert!(response.get("error").is_none(), "{response}");
        if response["result"]["structuredContent"]["phase"] == "ready" {
            assert!(lease.exists());
            break response["result"]["structuredContent"]["snapshot"].clone();
        }
        assert!(Instant::now() < deadline, "{response}");
        thread::sleep(Duration::from_millis(25));
    };
    fs::write(repo.path().join("main.rs"), "pub fn updated_target() {}\n").unwrap();
    let report_path = lease.with_file_name("quality-worker-status.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    // No requests until the owning dispatcher has refreshed and quality analyzed it.
    let updated = loop {
        if let Ok(bytes) = fs::read(&report_path)
            && let Ok(report) = serde_json::from_slice::<Value>(&bytes)
            && report["phase"] == "ready"
            && report["snapshot"] != initial
        {
            break report["snapshot"].clone();
        }
        assert!(
            Instant::now() < deadline,
            "idle owner did not publish the edit"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(snapshot(&mcp.status(repo.path())), updated);
}

#[test]
fn only_shared_generation_changes_wait_on_quality_graph_lock() {
    let repo = Fixture::new();
    let mut mcp = Mcp::start(repo.path());
    assert!(mcp.status(repo.path()).get("result").is_some());
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(repo.path().join(".git/cgrx/managed/quality-runtime.lock"))
        .unwrap();
    lock.lock().unwrap();

    fs::write(repo.path().join("main.rs"), "pub fn dirty_target() {}\n").unwrap();
    let dirty = mcp.status(repo.path());
    assert_eq!(
        dirty["result"]["structuredContent"]["changed_paths"],
        json!(["main.rs"]),
        "{dirty}",
    );
    let search = mcp.request(
        "tools/call",
        json!({"name":"search_graph","arguments":{"repo":repo.path(),"query":"dirty_target"}}),
    );
    assert!(
        search["result"]["structuredContent"]
            .to_string()
            .contains("dirty_target"),
        "{search}",
    );
    assert_eq!(
        search["result"]["structuredContent"]["snapshot"],
        dirty["result"]["structuredContent"]["snapshot"],
    );

    git(repo.path(), &["add", "main.rs"]);
    git(repo.path(), &["commit", "-qm", "dirty becomes committed"]);
    let response = mcp
        .try_request(
            "tools/call",
            json!({
                "name":"status","arguments":{"repo":repo.path()}
            }),
            Duration::from_secs(5),
        )
        .expect("bounded wait");
    assert_eq!(
        response["error"]["data"]["code"], "cgrx.quality_busy",
        "{response}"
    );
    drop(lock);
    let current = mcp.status(repo.path());
    assert_eq!(
        snapshot(&current)["repo_revision"],
        git_output(repo.path(), &["rev-parse", "HEAD"]).trim(),
        "{current}",
    );
}
