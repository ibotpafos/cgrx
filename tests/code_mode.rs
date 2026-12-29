//! End-to-end integration tests for Native Rust Code Mode (`execute`, `search`, `describe`)
//! across single-repo `serve`, `serve --multi-repo`, and `daemon` + `connect`.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_cgrx")
}

fn temp_dir(prefix: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn init_git_repo(root: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(root).unwrap();
    for (rel, body) in files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
    }
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["add", "."]);
    run(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
}

struct McpClient {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(binary());
        cmd.args(args)
            .env("CGRX_MEMORY_EMBEDDINGS", "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn cgrx");
        let stdout = child.stdout.take().unwrap();
        let mut client = Self {
            child,
            reader: BufReader::new(stdout),
            next_id: 0,
        };
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "cgrx-code-mode-test", "version": "1" }
            }),
        );
        assert!(init.get("result").is_some(), "init failed: {init}");
        if !args.contains(&"classic") {
            let instructions = init["result"]["instructions"].as_str().unwrap_or("");
            assert!(
                instructions.contains("Native Code Mode"),
                "expected Code Mode initialize instructions, got: {instructions}"
            );
        }
        client
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": self.next_id,
            "method": method,
            "params": params,
        });
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{frame}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad JSON frame ({e}): {line:?}"))
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(resp.get("error").is_none(), "rpc error: {resp}");
        resp["result"]["structuredContent"].clone()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn documented_turns_work_with_both_response_profiles() {
    let repo = temp_dir("cgrx-cm-docs");
    init_git_repo(
        &repo,
        &[
            (
                "service.py",
                "def Router():\n    return 1\ndef invokeRouter():\n    return Router()\n",
            ),
            (
                "hints.py",
                "def callback():\n    pass\ndef dispatch(obj):\n    obj.callback()\n",
            ),
        ],
    );
    let examples: Vec<Value> = include_str!("../docs/code-mode.md")
        .split("### Example multi-turn session")
        .nth(1)
        .unwrap()
        .split("## In-REPL API")
        .next()
        .unwrap()
        .split("```json\n")
        .skip(1)
        .map(|s| serde_json::from_str(s.split("```").next().unwrap()).unwrap())
        .collect();
    assert_eq!(examples.len(), 2);
    for profile in ["full", "token-efficient"] {
        let mut client = McpClient::spawn(
            &[
                "serve",
                "--multi-repo",
                "--toolset",
                "full",
                "--response-profile",
                profile,
            ],
            &[],
        );
        let mut first = examples[0].clone();
        first["repo"] = json!(repo);
        let result = client.call("execute", first);
        assert_eq!(result["result"]["top"], "Router", "{result}");
        assert_eq!(result["result"]["outlineCount"], 2, "{result}");
        let usages = client.call("execute", examples[1].clone());
        assert_eq!(usages["result"]["callers"], 1, "{usages}");
        let page = client.call(
            "execute",
            json!({"code":"(await cgrx.search({query:'Router', limit:1})).page.has_more"}),
        );
        assert_eq!(page["partial"], true, "{page}");
        assert_eq!(page["reasons"], json!(["pagination"]));
        assert_eq!(page["next_action"], "fetch_next_page");
        let hints = client.call(
            "execute",
            json!({"code":
            "await cgrx.usages({symbol:'callback', path:'hints.py'})"}),
        );
        assert_eq!(
            hints["result"]["reference_hints"][0]["basis"], "call_syntax",
            "{hints}"
        );
        assert_eq!(
            hints["result"]["reference_hints"][0]["confidence"],
            "unverified"
        );
        assert_eq!(
            hints["result"]["total"]
                .as_u64()
                .or_else(|| hints["result"]["n"].as_u64()),
            Some(0)
        );
    }
    fs::remove_dir_all(repo).unwrap();
}

#[test]
fn multi_repo_defaults_to_code_mode_with_stateful_repl_and_memory() {
    let dir = temp_dir("cgrx-cm-multi");
    let repo = dir.join("app");
    init_git_repo(
        &repo,
        &[(
            "src/service.ts",
            "export function computeTotal(x: number): number { return x * 2; }\n\
             export function checkout(v: number): number { return computeTotal(v) + 1; }\n",
        )],
    );
    let repo_str = repo.to_string_lossy().into_owned();

    let mut client = McpClient::spawn(&["serve", "--multi-repo", "--toolset", "full"], &[]);
    let list = client.request("tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["execute", "search", "describe"]);

    // Discovery: search & describe
    let found = client.call("search", json!({ "query": "outline" }));
    assert!(
        found["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["method"] == "cgrx.get_outline")
    );
    let desc = client.call("describe", json!({ "method": "search" }));
    assert_eq!(desc["method"], "cgrx.search_graph");
    assert!(desc["typescript"].as_str().unwrap().contains("query"));

    // Turn 1: bind repo, run parallel status + search_graph, keep variables in REPL
    let t1 = client.call(
        "execute",
        json!({
            "repo": repo_str,
            "code": "const [s, g] = await Promise.all([cgrx.status({brief:true}), cgrx.search({query:'computeTotal'})]); const hit = g.matches[0]; ({ freshness: s.freshness, symbol: hit.symbol, path: hit.path })"
        }),
    );
    assert!(t1.get("error").is_none(), "t1 failed: {t1}");
    assert_eq!(t1["result"]["symbol"], "computeTotal");
    assert_eq!(t1["result"]["path"], "src/service.ts");
    assert_eq!(t1["calls"], 2);

    // Turn 2: reuse `hit` without passing repo again; trace callers + write & recall memory
    let t2 = client.call(
        "execute",
        json!({
            "code": "const u = await cgrx.usages({ symbol: hit.symbol, path: hit.path, limit: 10 }); const rec = await cgrx.memory.record({ fact: 'computeTotal is called by checkout', confidence: 950, memory_kind: 'semantic', path: hit.path }); const recalled = await cgrx.memory.recall({ query: 'computeTotal', limit: 5 }); ({ callers: u.usages.map(x => x.source.symbol), recorded: Boolean(rec.record?.id || rec.id), recalledCount: recalled.results.length })"
        }),
    );
    assert!(t2.get("error").is_none(), "t2 failed: {t2}");
    assert_eq!(t2["result"]["callers"], json!(["checkout"]));
    assert_eq!(t2["result"]["recorded"], true);
    assert!(t2["result"]["recalledCount"].as_u64().unwrap() >= 1);

    // Turn 3: pagination when output exceeds tiny budget
    let big = client.call(
        "execute",
        json!({
            "budget": 256,
            "code": "Array.from({length: 120}, (_, i) => ({ idx: i, name: 'long_symbol_identifier_' + i }))"
        }),
    );
    assert_eq!(big["truncated"], true);
    assert_eq!(big["next_action"], "read_handle");
    let handle = big["handle"].as_str().unwrap().to_owned();
    let mut combined = big["json"].as_str().unwrap().to_owned();
    let mut next = big["next"].as_u64();
    while let Some(offset) = next {
        let page = client.call(
            "execute",
            json!({ "handle": handle, "offset": offset, "budget": 256 }),
        );
        combined.push_str(page["json"].as_str().unwrap());
        next = page["next"].as_u64();
    }
    let parsed: Value = serde_json::from_str(&combined).unwrap();
    assert_eq!(parsed["result"].as_array().unwrap().len(), 120);

    // Turn 4: reset clears persistent vars
    let reset = client.call("execute", json!({ "reset": true, "code": "typeof hit" }));
    assert_eq!(reset["result"], "undefined");

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn read_only_policy_and_classic_mode_fallback_work() {
    let dir = temp_dir("cgrx-cm-policy");
    let repo = dir.join("app");
    init_git_repo(&repo, &[("main.py", "def alpha():\n    return 1\n")]);
    let repo_str = repo.to_string_lossy().into_owned();

    // --read-only blocks memory_record and validate_change({run:true})
    let mut ro = McpClient::spawn(
        &["serve", "--multi-repo", "--toolset", "full", "--read-only"],
        &[],
    );
    let denied = ro.call(
        "execute",
        json!({
            "repo": repo_str,
            "code": "const a = await cgrx.validate_change({ run: true }).nothrow(); ({ ok: a.ok, code: a.error?.code, hasRecord: typeof cgrx.memory.record })"
        }),
    );
    assert_eq!(denied["result"]["ok"], false);
    assert_eq!(denied["result"]["code"], "cgrx.denied");
    assert_eq!(denied["result"]["hasRecord"], "undefined");

    // --mode classic restores the individual tool surface
    let mut classic = McpClient::spawn(
        &[
            "serve",
            "--multi-repo",
            "--mode",
            "classic",
            "--toolset",
            "standard",
        ],
        &[],
    );
    let list = classic.request("tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.len() >= 25, "expected classic toolset, got {names:?}");
    assert!(names.contains(&"search_graph"));
    assert!(!names.contains(&"execute"));

    // cgrx schema --types prints TypeScript declarations
    let dts = Command::new(binary())
        .args(["schema", "--types", "--toolset", "standard"])
        .output()
        .unwrap();
    assert!(dts.status.success());
    let dts_text = String::from_utf8(dts.stdout).unwrap();
    assert!(dts_text.contains("interface CgrxAPI"));
    assert!(dts_text.contains("declare const cgrx: CgrxAPI;"));

    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn daemon_isolates_per_client_repl_and_supports_cross_repo_scripting() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("cgrx-cm-daemon");
    let sock_dir = dir.join("run");
    fs::create_dir_all(&sock_dir).unwrap();
    fs::set_permissions(&sock_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let sock = sock_dir.join("graph.sock");

    let repo_a = dir.join("alpha");
    let repo_b = dir.join("beta");
    init_git_repo(
        &repo_a,
        &[("a.ts", "export function alphaFn() { return 1; }\n")],
    );
    init_git_repo(
        &repo_b,
        &[("b.ts", "export function betaFn() { return 2; }\n")],
    );

    let registry = dir.join("projects.json");
    fs::write(&registry, json!([repo_a, repo_b]).to_string()).unwrap();
    let mut daemon = Command::new(binary())
        .args([
            "daemon",
            sock.to_str().unwrap(),
            "--toolset",
            "standard",
            "--registry",
            registry.to_str().unwrap(),
        ])
        .env("CGRX_MEMORY_EMBEDDINGS", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut daemon_out = BufReader::new(daemon.stdout.take().unwrap());
    let mut ready = String::new();
    daemon_out.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "ready");

    let mut c1 = McpClient::spawn(&["connect", sock.to_str().unwrap()], &[]);
    let mut c2 = McpClient::spawn(&["connect", sock.to_str().unwrap()], &[]);

    // Client 1 stores a session variable and inspects BOTH repos in one script!
    let r1 = c1.call(
        "execute",
        json!({
            "repo": repo_a.to_string_lossy(),
            "input": { "other": repo_b.to_string_lossy() },
            "code": "const secretVar = 'from_c1'; const [a, b] = await Promise.all([cgrx.search({query:'alphaFn'}), cgrx.at(input.other).search({query:'betaFn'})]); ({ a: a.matches[0].symbol, b: b.matches[0].symbol })"
        }),
    );
    assert!(r1.get("error").is_none(), "r1 failed: {r1}");
    assert_eq!(r1["result"]["a"], "alphaFn");
    assert_eq!(r1["result"]["b"], "betaFn");

    // Client 2 must NOT see Client 1's `secretVar`!
    let r2 = c2.call("execute", json!({ "code": "typeof secretVar" }));
    assert_eq!(r2["result"], "undefined");

    // Client 1 still sees its own `secretVar`!
    let r1_again = c1.call("execute", json!({ "code": "secretVar" }));
    assert_eq!(r1_again["result"], "from_c1");

    drop(c1);
    drop(c2);
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn multi_repo_cross_graph_discovers_current_root_package_provider() {
    let dir = temp_dir("cgrx-cm-cross-graph");
    let consumer = dir.join("consumer");
    let provider = dir.join("provider");
    init_git_repo(
        &consumer,
        &[(
            "main.ts",
            "import {run} from '@org/api';\nexport const result = run();\n",
        )],
    );
    init_git_repo(
        &provider,
        &[
            (
                "package.json",
                r#"{"name":"@org/api","description":"private fixture"}"#,
            ),
            ("main.ts", "export function run() { return 1; }\n"),
        ],
    );
    let repos = json!([
        consumer.canonicalize().unwrap(),
        provider.canonicalize().unwrap()
    ]);
    let mut client = McpClient::spawn(&["serve", "--multi-repo", "--toolset", "full"], &[]);
    let execute = |client: &mut McpClient| {
        client.call(
            "execute",
            json!({"code":format!("await cgrx.crossRepoGraph({{repos:{repos}}})"),"budget":8000}),
        )
    };
    let result = execute(&mut client);
    let edges = result["result"]["edges"].as_array().expect("graph edges");
    assert_eq!(edges.len(), 1, "{result}");
    assert_eq!(edges[0]["provider_repo"], repos[1]);
    assert_eq!(edges[0]["provider_binding"], "package_json");
    assert!(!result.to_string().contains("private fixture"));

    std::fs::write(provider.join("package.json"), r#"{"name":"@org/renamed"}"#).unwrap();
    let result = execute(&mut client);
    assert_eq!(result["result"]["edges"], json!([]), "{result}");
    drop(client);
    std::fs::remove_dir_all(dir).unwrap();
}
