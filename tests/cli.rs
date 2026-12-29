use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cgrx"));
    command.env("CGRX_RESPONSE_PROFILE", "full");
    command.env("CGRX_MCP_MODE", "classic");
    command
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        Self::with_nonce(label, nonce)
    }

    fn with_nonce(label: &str, nonce: u128) -> Self {
        let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "cgrx-cli-{label}-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("exclusively create test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("git executable")
            .success()
    );
}

fn read_json_line(reader: &mut impl BufRead) -> serde_json::Value {
    let mut line = String::new();
    reader.read_line(&mut line).expect("response reads");
    serde_json::from_str(&line).expect("response is JSON")
}

#[test]
fn managed_bootstrap_reads_committed_blobs_through_one_git_batch_process() {
    let repository = TestDirectory::new("batched-git-bootstrap-repo");
    let wrapper = TestDirectory::new("batched-git-bootstrap-wrapper");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        fs::write(
            repository.path().join(name),
            format!("fn {}() {{}}\n", &name[..1]),
        )
        .expect("write source fixture");
    }
    git(repository.path(), &["add", "."]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("locate git");
    assert!(real_git.status.success());
    let real_git = String::from_utf8(real_git.stdout)
        .expect("git path is UTF-8")
        .trim()
        .to_owned();
    let log = wrapper.path().join("git.log");
    let script = wrapper.path().join("git");
    fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GIT_WRAPPER_LOG\"\nexec \"$REAL_GIT\" \"$@\"\n",
    )
    .expect("write git wrapper");
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();
    let path = format!(
        "{}:{}",
        wrapper.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = cli()
        .arg("serve")
        .current_dir(repository.path())
        .env("PATH", path)
        .env("REAL_GIT", real_git)
        .env("GIT_WRAPPER_LOG", &log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts")
        .wait_with_output()
        .expect("serve exits at EOF");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let trace = fs::read_to_string(log).expect("wrapper log exists");
    let mut commands = trace
        .lines()
        .map(|line| line.strip_prefix("--no-replace-objects ").unwrap_or(line));
    let cat_file_calls: Vec<_> = commands
        .clone()
        .filter(|line| line.starts_with("cat-file "))
        .collect();
    assert_eq!(cat_file_calls, ["cat-file --batch"]);
    assert!(
        commands.all(|line| !line.starts_with("status --porcelain")),
        "committed bootstrap must not scan the working tree: {trace}"
    );
}

#[test]
fn schema_count_is_machine_readable_and_within_reviewed_runtime_tool_budget() {
    let output = cli()
        .args(["schema", "--count-tokens"])
        .output()
        .expect("schema command executes");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("schema output is UTF-8");
    let count: u32 = stdout
        .trim()
        .strip_prefix("schema_tokens=")
        .expect("stable schema count prefix")
        .parse()
        .expect("schema count is numeric");
    // 2700 covered the 16-tool schema before find_similar (duplicate-body
    // lookup over deterministic fingerprints) joined the reviewed surface.
    // Four typed memory commands, symbol selectors and bounded code recall
    // used a reviewed 5300-token envelope for the alpha.17 tool contract.
    // Partial orient scopes and actionable memory/test-run/workflow guidance
    // use a reviewed 5600-token envelope. Advertised compatibility aliases and
    // the explicit HEAD baseline guard use a reviewed 5750-token envelope.
    // Keep a tight ceiling so further growth remains visible in review.
    // Reviewed quality inventory, producer health and triage schemas are included.
    assert!(count <= 7000, "schema count was {count}");
}

#[test]
fn skill_vectors_fail_closed_without_the_local_model() {
    let output = cli()
        .env("CGRX_MEMORY_EMBEDDINGS", "off")
        .args(["skill", "embed", "query"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["status"], "unavailable");
}

#[test]
fn rules_projection_keeps_unlisted_rules_verbatim_and_rejects_stale_sources() {
    use sha2::{Digest, Sha256};
    let temp = TestDirectory::new("rules-projection");
    let repo = temp.path().canonicalize().unwrap();
    let source = "# Project\n\nNever deploy without approval.\n\n## Release steps\n\nRead the release receipt.\n\n### Verification\n\nCompare the revision.\n\n## Testing\n\nRun the required tests.\n";
    let agents = repo.join("AGENTS.md");
    fs::write(&agents, source).unwrap();
    let manifest = repo.join("policy.json");
    fs::write(&manifest, serde_json::json!({"projects":[{
        "repo":repo,
        "sha256":format!("{:x}", Sha256::digest(source.as_bytes())),
        "routes":[{"id":"release","heading":"Release steps","before":"Before a release, load these steps."}]
    }]}).to_string()).unwrap();
    let invoke = |args: &[&str]| {
        cli()
            .arg("rules")
            .args(args)
            .arg("--manifest")
            .arg(&manifest)
            .arg("--repo")
            .arg(&repo)
            .output()
            .unwrap()
    };
    let startup = invoke(&["startup"]);
    assert!(
        startup.status.success(),
        "{}",
        String::from_utf8_lossy(&startup.stderr)
    );
    let projected: serde_json::Value = serde_json::from_slice(&startup.stdout).unwrap();
    let text = projected["text"].as_str().unwrap();
    assert!(text.contains("Never deploy without approval."));
    assert!(text.contains("## Testing\n\nRun the required tests."));
    assert!(text.contains("Before a release, load these steps."));
    assert!(!text.contains("Compare the revision"));
    let read = invoke(&["read", "--id", "release"]);
    assert!(read.status.success());
    let loaded: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(
        loaded["text"],
        "## Release steps\n\nRead the release receipt.\n\n### Verification\n\nCompare the revision.\n\n"
    );
    assert!(!invoke(&["read", "--id", "missing"]).status.success());
    let home = TestDirectory::new("rules-home");
    fs::create_dir(home.path().join(".codex")).unwrap();
    fs::write(home.path().join(".codex/AGENTS.md"), source).unwrap();
    let mut policy: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let mut shared = policy["projects"][0].clone();
    shared["repo"] = serde_json::json!("@global");
    policy["projects"].as_array_mut().unwrap().push(shared);
    fs::write(&manifest, policy.to_string()).unwrap();
    let global = cli()
        .env("HOME", home.path())
        .args([
            "rules",
            "read",
            "--repo",
            "@global",
            "--id",
            "release",
            "--manifest",
        ])
        .arg(&manifest)
        .output()
        .unwrap();
    assert!(global.status.success());
    assert_eq!(global.stdout, read.stdout);
    fs::write(repo.join("AGENTS.override.md"), "override").unwrap();
    assert!(!invoke(&["startup"]).status.success());
    fs::remove_file(repo.join("AGENTS.override.md")).unwrap();
    fs::write(&agents, format!("{source}\nNew mandatory rule.")).unwrap();
    assert!(!invoke(&["startup"]).status.success());
    assert!(!invoke(&["read", "--id", "release"]).status.success());
}

#[test]
fn skill_catalog_selects_scoped_packages_and_loads_reviewed_text() {
    let temp = TestDirectory::new("skill-catalog");
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("project");
    let other = root.join("other");
    let global = root.join("global");
    let local = repo.join("skill");
    for dir in [&local.join("references"), &global, &other] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(global.join("SKILL.md"), "# Global workflow").unwrap();
    let project_skill = "# Project workflow\n\nRead the project rules.\n\n## Run\n\nUse the test runner.\n\n```md\n## Example heading\n```\n\n## Publish\n\nUse the release procedure.\n";
    fs::write(local.join("SKILL.md"), project_skill).unwrap();
    fs::write(local.join("references/setup.md"), "# Setup").unwrap();
    fs::write(local.join("run.sh"), "exit 1").unwrap();
    std::os::unix::fs::symlink(global.join("SKILL.md"), local.join("references/link.md")).unwrap();
    let manifest = root.join("catalog.json");
    fs::write(&manifest, serde_json::json!({"skills":[
        {"id":"vitest","description":"Frontend component tests","root":global},
        {"id":"vitest","description":"Project tests","aliases":["тест предпросмотра"],"root":local,"repo":repo},
        {"id":"go-testing","description":"Go unit tests","root":global}
    ]}).to_string()).unwrap();

    let invoke = |repo: &Path, args: &[&str]| {
        cli()
            .arg("skill")
            .args(args)
            .arg("--catalog")
            .arg(&manifest)
            .arg("--repo")
            .arg(repo)
            .output()
            .unwrap()
    };
    let decode = |out: std::process::Output| -> serde_json::Value {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let listed = decode(invoke(&repo, &["search", "--query", "тест предпросмотра"]));
    let found = &listed["matches"][0];
    assert_eq!(found["id"], "vitest");
    assert_eq!(found["scope"], "project");
    assert!(found.get("text").is_none());
    let version = found["version"].as_str().unwrap();
    let load = ["load", "--id", "vitest", "--version", version];
    assert_eq!(decode(invoke(&repo, &load))["text"], project_skill);
    let selected = decode(invoke(
        &repo,
        &[&load[..], &["--sections", "[\"Run\"]"]].concat(),
    ));
    assert_eq!(selected["version"], version);
    assert_eq!(selected["sections"], serde_json::json!(["Run"]));
    let text = selected["text"].as_str().unwrap();
    assert!(text.contains("Read the project rules."));
    assert!(text.contains("Use the test runner."));
    assert!(text.contains("## Example heading"));
    assert!(!text.contains("release procedure"));
    let outline = decode(invoke(&repo, &[&load[..], &["--sections", "[]"]].concat()));
    assert_eq!(
        outline["outline"],
        serde_json::json!(["Project workflow", "Run", "Publish"])
    );
    assert!(outline.get("text").is_none());
    assert!(
        !invoke(
            &repo,
            &[&load[..], &["--sections", "[\"Example heading\"]"]].concat()
        )
        .status
        .success()
    );
    assert_eq!(
        decode(invoke(
            &repo,
            &[&load[..], &["--file", "references/setup.md"]].concat()
        ))["text"],
        "# Setup"
    );
    for bad in [
        "run.sh",
        "references/../SKILL.md",
        "references/link.md",
        "/etc/passwd",
    ] {
        assert!(
            !invoke(&repo, &[&load[..], &["--file", bad]].concat())
                .status
                .success()
        );
    }
    assert!(!invoke(&other, &load).status.success());
    assert_eq!(
        decode(invoke(&other, &["search", "--query", "vitest"]))["matches"][0]["scope"],
        "global"
    );
    assert_eq!(
        decode(invoke(&repo, &["search", "--query", "unmatched"]))["matches"],
        serde_json::json!([])
    );
    let queries = serde_json::json!([
        {"key":"local", "repo":repo, "query":"vitest"},
        {"key":"again", "repo":repo, "query":"тест предпросмотра"},
        {"key":"global", "repo":other, "query":"vitest"},
        {"key":"ambiguous", "repo":other, "query":"tests"},
        {"key":"empty", "repo":other, "query":"unmatched"},
        {"key":"bad-root", "repo":"relative", "query":"vitest"}
    ]);
    let batch = |queries: serde_json::Value| {
        cli()
            .args(["skill", "resolve", "--catalog"])
            .arg(&manifest)
            .arg("--requests")
            .arg(queries.to_string())
            .output()
            .unwrap()
    };
    let resolved = decode(batch(queries.clone()));
    assert_eq!(resolved["documents"].as_array().unwrap().len(), 2);
    assert_eq!(resolved["documents"][0]["text"], project_skill);
    assert_eq!(resolved["documents"][0]["version"], version);
    assert_eq!(resolved["documents"][1]["text"], "# Global workflow");
    assert_eq!(resolved["results"][0]["document"], 0);
    assert_eq!(resolved["results"][1]["document"], 0);
    assert_eq!(resolved["results"][2]["document"], 1);
    assert_eq!(resolved["results"][3]["status"], "needs_selection");
    let candidates = resolved["results"][3]["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate["version"].is_string())
    );
    assert_eq!(resolved["results"][4]["status"], "no_match");
    assert_eq!(resolved["results"][5]["status"], "error");
    assert!(
        !batch(serde_json::json!([queries[0], queries[0]]))
            .status
            .success()
    );
    let sliced = decode(batch(serde_json::json!([
        {"key":"run", "repo":repo, "query":"vitest", "sections":["Run"]},
        {"key":"same", "repo":repo, "query":"vitest", "sections":["Run"]},
        {"key":"release", "repo":repo, "query":"vitest", "sections":["Publish"]},
        {"key":"invalid", "repo":repo, "query":"vitest", "sections":["Example heading"]}
    ])));
    assert_eq!(sliced["documents"].as_array().unwrap().len(), 2);
    assert_eq!(
        sliced["results"][0]["document"],
        sliced["results"][1]["document"]
    );
    assert_eq!(sliced["documents"][0]["text"], selected["text"]);
    assert_eq!(
        sliced["documents"][1]["sections"],
        serde_json::json!(["Publish"])
    );
    assert_eq!(sliced["results"][3]["status"], "error");
    fs::write(local.join("SKILL.md"), "# Updated workflow").unwrap();
    assert!(!invoke(&repo, &load).status.success());
}

#[test]
fn skill_install_creates_user_skill_and_removes_legacy_agent_block() {
    let home = TestDirectory::new("skill-home");
    let codex = home.path().join(".codex");
    fs::create_dir_all(&codex).expect("create Codex config directory");
    let agents = codex.join("AGENTS.md");
    fs::write(
        &agents,
        concat!(
            "# Existing rule\n\n",
            "<!-- cgrx-agent:start -->\n",
            "legacy CGRX workflow\n",
            "<!-- cgrx-agent:end -->\n\n",
            "# Preserved rule\n",
        ),
    )
    .expect("write legacy agent rules");
    let malformed_skill = home.path().join(".agents/skills/cgrx-code-discovery");
    fs::create_dir_all(malformed_skill.parent().unwrap()).expect("create skills directory");
    fs::write(&malformed_skill, "stale file").expect("write malformed skill target");

    let first = cli()
        .args(["skill", "install"])
        .env("HOME", home.path())
        .output()
        .expect("skill install executes");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );

    let skill = home
        .path()
        .join(".agents/skills/cgrx-code-discovery/SKILL.md");
    let instructions = fs::read_to_string(&skill).expect("installed SKILL.md");
    assert!(instructions.starts_with("---\nname: cgrx-code-discovery\n"));
    assert!(instructions.contains("check_index_coverage"));
    let papr = skill.parent().unwrap().join("references/papr.md");
    let papr_instructions = fs::read_to_string(&papr).expect("bundled Papr reference is installed");
    assert!(instructions.contains("references/papr.md"));
    assert!(papr_instructions.contains("v0.1.0-alpha.22"));
    assert!(papr_instructions.contains("global `cgrx`"));
    assert!(papr_instructions.contains("matching Papr index"));
    assert!(
        skill
            .parent()
            .unwrap()
            .join("references/change-verification.md")
            .is_file()
    );
    assert!(
        skill
            .parent()
            .unwrap()
            .join("references/budgeted-context.md")
            .is_file()
    );
    assert!(skill.parent().unwrap().join("agents/openai.yaml").is_file());
    assert!(
        skill
            .parent()
            .unwrap()
            .join("references/agent-memory.md")
            .is_file()
    );

    let remaining = fs::read_to_string(&agents).expect("migrated agent rules");
    assert!(remaining.contains("# Existing rule"));
    assert!(remaining.contains("# Preserved rule"));
    assert!(!remaining.contains("cgrx-agent"));
    assert!(!remaining.contains("legacy CGRX workflow"));
    let backup = fs::read_to_string(codex.join("AGENTS.md.cgrx-backup"))
        .expect("pre-migration agent rules are backed up");
    assert!(backup.contains("legacy CGRX workflow"));

    let second = cli()
        .args(["skill", "install"])
        .env("HOME", home.path())
        .output()
        .expect("repeat skill install executes");
    assert!(second.status.success());
    assert_eq!(
        fs::read_to_string(&skill).expect("skill remains readable"),
        instructions
    );
    assert_eq!(
        fs::read_to_string(&agents).expect("agent rules remain readable"),
        remaining
    );
    fs::remove_file(&papr).expect("simulate an incomplete skill installation");
    let repair = cli()
        .args(["skill", "install"])
        .env("HOME", home.path())
        .output()
        .expect("repair skill install executes");
    assert!(repair.status.success());
    assert_eq!(
        fs::read_to_string(&papr).expect("Papr reference is restored"),
        papr_instructions
    );
}

#[test]
fn usage_report_aggregates_cold_warm_metadata_without_leaking_payloads() {
    let directory = TestDirectory::new("usage-report");
    let log = directory.path().join("usage.jsonl");
    fs::write(
        &log,
        concat!(
            "{\"event\":\"tool_call\",\"timestamp_ms\":1,\"client\":\"codex\",\"session\":\"c1\",\"tool\":\"status\",\"ok\":true,\"latency_us\":1000,\"request_bytes\":10,\"response_bytes\":20,\"query\":\"SECRET_QUERY\",\"arguments\":{\"path\":\"/secret/repo\"}}\n",
            "{\"event\":\"tool_call\",\"timestamp_ms\":2,\"client\":\"codex\",\"session\":\"c1\",\"tool\":\"search_graph\",\"ok\":true,\"latency_us\":3000,\"request_bytes\":30,\"response_bytes\":40}\n",
            "{\"event\":\"tool_call\",\"timestamp_ms\":3,\"client\":\"opencode\",\"session\":\"o1\",\"tool\":\"status\",\"ok\":false,\"error_code\":\"cgrx.invalid_arguments\",\"latency_us\":2000,\"request_bytes\":50,\"response_bytes\":60}\n",
            "{\"event\":\"tool_call\",\"timestamp_ms\":4,\"client\":\"opencode\",\"session\":\"o1\",\"tool\":\"status\",\"ok\":true,\"latency_us\":4000,\"request_bytes\":70,\"response_bytes\":80}\n",
            "{\"event\":\"startup\",\"query\":\"ANOTHER_SECRET\"}\n",
        ),
    )
    .expect("write usage fixture");

    let output = cli()
        .args(["usage-report", "--log"])
        .arg(&log)
        .arg("--json")
        .output()
        .expect("usage report executes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("report output is UTF-8");
    assert!(!stdout.contains("SECRET_QUERY"));
    assert!(!stdout.contains("ANOTHER_SECRET"));
    assert!(!stdout.contains("/secret/repo"));
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("report is JSON");
    assert_eq!(report["events"], 4);
    assert_eq!(report["ignored_events"], 1);
    assert_eq!(report["sessions"], 2);
    assert_eq!(report["totals"]["calls"], 4);
    assert_eq!(report["totals"]["ok"], 3);
    assert_eq!(report["totals"]["request_bytes"], 160);
    assert_eq!(report["totals"]["response_bytes"], 200);
    assert_eq!(
        report["routing"]["error_counts"]["cgrx.invalid_arguments"],
        1
    );
    assert_eq!(report["phases"]["cold"]["calls"], 2);
    assert_eq!(report["phases"]["cold"]["latency_us"]["p50"], 1000);
    assert_eq!(report["phases"]["cold"]["latency_us"]["p95"], 2000);
    assert_eq!(report["phases"]["warm"]["calls"], 2);
    assert_eq!(report["phases"]["warm"]["latency_us"]["p50"], 3000);
    assert_eq!(report["phases"]["warm"]["latency_us"]["p95"], 4000);
    assert_eq!(report["groups"].as_array().unwrap().len(), 4);
    assert_eq!(report["groups"][0]["client"], "codex");
    assert_eq!(report["groups"][0]["session"], "c1");
    assert_eq!(report["groups"][0]["tool"], "search_graph");
    assert_eq!(report["groups"][0]["ok"], true);
    assert_eq!(
        report["tools"]["status"]["error_counts"]["cgrx.invalid_arguments"],
        1
    );
    assert_eq!(
        report["clients"]["opencode"]["error_counts"]["cgrx.invalid_arguments"],
        1
    );
}

#[test]
fn usage_report_directory_skips_probes_and_tolerates_malformed_rows() {
    let directory = TestDirectory::new("usage-report-tree");
    let regular = directory.path().join("release/codex");
    let probes = directory.path().join("release/probes/codex");
    fs::create_dir_all(&regular).expect("create regular usage directory");
    fs::create_dir_all(&probes).expect("create probe usage directory");
    fs::write(
        regular.join("regular.jsonl"),
        concat!(
            "{\"event\":\"tool_call\",\"timestamp_ms\":1,\"client\":\"codex\",\"session\":\"regular\",\"tool\":\"status\",\"ok\":true,\"latency_us\":10,\"request_bytes\":1,\"response_bytes\":2}\n",
            "malformed\n"
        ),
    )
    .expect("write regular usage");
    fs::write(
        probes.join("probe.jsonl"),
        "{\"event\":\"tool_call\",\"timestamp_ms\":2,\"client\":\"probe:codex\",\"session\":\"probe\",\"tool\":\"status\",\"ok\":true,\"latency_us\":20,\"request_bytes\":1,\"response_bytes\":2}\n",
    )
    .expect("write probe usage");

    let output = cli()
        .args(["usage-report", "--log-dir"])
        .arg(directory.path())
        .arg("--json")
        .output()
        .expect("recursive usage report executes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("default report is JSON");
    assert_eq!(report["events"], 1);
    assert_eq!(report["ignored_events"], 1);
    assert_eq!(report["inputs"]["files"], 1);
    assert_eq!(report["inputs"]["include_probes"], false);

    let output = cli()
        .args(["usage-report", "--log-dir"])
        .arg(directory.path())
        .args(["--json", "--include-probes"])
        .output()
        .expect("usage report with probes executes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("probe report is JSON");
    assert_eq!(report["events"], 2);
    assert_eq!(report["ignored_events"], 1);
    assert_eq!(report["inputs"]["files"], 2);
    assert_eq!(report["inputs"]["include_probes"], true);
}

#[test]
fn serve_without_flags_uses_the_managed_runtime_for_the_current_repository() {
    let repository = TestDirectory::new("default-managed-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function defaultManagedTarget() { return 42; }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let mut child = cli()
        .arg("serve")
        .current_dir(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(
            format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":1,
                    "method":"tools/call",
                    "params":{"name":"orient","arguments":{
                        "task":"defaultManagedTarget",
                        "budget":800,
                        "mode":"BOUNDED",
                        "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
                    }}
                })
            )
            .as_bytes(),
        )
        .expect("request writes");
    let output = child.wait_with_output().expect("serve exits at EOF");
    assert!(output.status.success());
    let response: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON response");
    let payload = &response["result"]["structuredContent"];
    assert_ne!(payload["snapshot"]["graph_generation"], 0);
    assert_eq!(
        payload["compiled"]["packed"]["records"][0]["text"],
        "defaultManagedTarget"
    );
}

#[test]
fn index_then_orient_commands_execute_the_real_runtime() {
    let repository = TestDirectory::new("repo");
    let state = TestDirectory::new("state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function target() { return 42; }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(
        indexed.status.success(),
        "{}",
        String::from_utf8_lossy(&indexed.stderr)
    );
    let indexed_json: serde_json::Value =
        serde_json::from_slice(&indexed.stdout).expect("index emits one JSON object");
    assert_eq!(indexed_json["indexed_files"], 1);

    let oriented = cli()
        .args(["orient", "--state"])
        .arg(state.path())
        .args([
            "--task",
            "target",
            "--budget",
            "800",
            "--scope",
            r#"["main.ts"]"#,
        ])
        .output()
        .expect("orient executes");
    assert!(
        oriented.status.success(),
        "{}",
        String::from_utf8_lossy(&oriented.stderr)
    );
    let oriented_json: serde_json::Value =
        serde_json::from_slice(&oriented.stdout).expect("orient emits one JSON object");
    assert_eq!(
        oriented_json["compiled"]["packed"]["records"][0]["path"],
        "main.ts"
    );
}

#[test]
fn orient_without_state_uses_the_managed_root_and_emits_real_records() {
    let repository = TestDirectory::new("managed-orient-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function managedCliTarget() { return 42; }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let output = cli()
        .args(["orient", "--root"])
        .arg(repository.path())
        .args([
            "--task",
            "managedCliTarget",
            "--budget",
            "800",
            "--scope",
            r#"["main.ts"]"#,
        ])
        .output()
        .expect("managed orient executes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("managed orient emits JSON");
    assert_ne!(response["snapshot"]["graph_generation"], 0);
    assert_eq!(
        response["compiled"]["packed"]["records"][0]["path"],
        "main.ts"
    );
    assert_eq!(
        response["compiled"]["packed"]["records"][0]["text"],
        "managedCliTarget"
    );
}

#[test]
fn bench_orient_measures_warm_queries_without_reopening_runtime() {
    let repository = TestDirectory::new("bench-orient-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.rs"),
        b"fn target() -> u32 { 42 }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let output = cli()
        .args(["bench", "orient", "--root"])
        .arg(repository.path())
        .args([
            "--samples",
            "3",
            "--task",
            "target",
            "--budget",
            "800",
            "--scope",
            "main.rs",
            "--json",
        ])
        .output()
        .expect("orient benchmark executes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("benchmark emits JSON");
    assert_eq!(report["scenario"], "orient");
    assert_eq!(report["samples"], 3);
    assert_eq!(report["records"], 1);
    assert!(report["warm_orient_us"]["sum"].as_u64().is_some());
    assert!(report["warm_orient_us"]["max"].as_u64().is_some());
    assert!(report["prepare_us"].as_u64().is_some());
    assert!(report["warm_repack_us"]["sum"].as_u64().is_some());
    assert!(report["warm_repack_us"]["max"].as_u64().is_some());
}

#[test]
fn retired_cli_commands_are_unknown() {
    for command in ["expand", "examples"] {
        let output = cli().arg(command).output().expect("CLI executes");
        assert_eq!(output.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(&format!("unknown command {command}"))
        );
    }
}

#[test]
fn status_cli_uses_the_managed_root_instead_of_a_zero_generation_snapshot() {
    let repository = TestDirectory::new("managed-status-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function statusTarget() { return 42; }\nexport function statusCaller() { return statusTarget(); }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);
    let revision = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repository.path())
        .output()
        .expect("revision reads");
    let revision = String::from_utf8(revision.stdout)
        .expect("revision is UTF-8")
        .trim()
        .to_owned();

    let output = cli()
        .args(["status", "--root"])
        .arg(repository.path())
        .arg("main.ts")
        .output()
        .expect("managed status executes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("managed status emits JSON-RPC");
    let payload = &response["result"]["structuredContent"];
    assert_eq!(payload["snapshot"]["repo_revision"], revision);
    assert_ne!(payload["snapshot"]["graph_generation"], 0);
    assert_eq!(payload["freshness"], "WATCHED");
    assert_eq!(payload["changed_paths"], serde_json::json!([]));
    assert_eq!(payload["graph"]["nodes"], 2);
    assert!(payload["graph"]["edges"].as_u64().unwrap() >= 1);
}

#[test]
fn serve_state_routes_mcp_calls_to_the_persistent_runtime() {
    let repository = TestDirectory::new("mcp-repo");
    let state = TestDirectory::new("mcp-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function target() { return 42; }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(
        indexed.status.success(),
        "{}",
        String::from_utf8_lossy(&indexed.stderr)
    );

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":"target",
                "budget":800,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    )
    .expect("orient request writes");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":2,
            "method":"tools/call",
            "params":{"name":"status","arguments":{"paths_or_scope":["main.ts"]}}
        })
    )
    .expect("status request writes");
    drop(stdin);

    let output = child.wait_with_output().expect("serve exits at EOF");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .expect("responses are UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("response is JSON"))
        .collect();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[0]["result"]["structuredContent"]["compiled"]["packed"]["records"][0]["path"],
        "main.ts"
    );
    assert_eq!(
        responses[0]["result"]["structuredContent"]["compiled"]["packed"]["records"][0]["text"],
        "target"
    );
    assert_eq!(
        responses[1]["result"]["structuredContent"]["freshness"],
        "PINNED"
    );
    assert_eq!(
        responses[1]["result"]["structuredContent"]["coverage"],
        serde_json::json!({
            "excluded_paths":[],
            "parser_error_ranges":[],
            "stale_paths":[],
            "traversal_truncated":false,
            "dynamic_dispatch":[]
        })
    );
    assert_eq!(
        responses[1]["result"]["structuredContent"]["coverage_gaps"],
        serde_json::json!([])
    );
}

#[test]
fn serve_state_returns_refactor_candidates_and_compact_projection_rows() {
    let repository = TestDirectory::new("mcp-refactor-repo");
    let state = TestDirectory::new("mcp-refactor-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.rs"),
        b"fn save(value: i32) {}\nfn first(input: i32) -> i32 { let prepared = input + 1; save(prepared); prepared }\nfn second(value: i32) -> i32 { let output = value + 9; save(output); output }\n",
    )
    .expect("write refactor fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);
    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(indexed.status.success());

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .args(["--toolset", "full"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut stdout = BufReader::new(stdout);
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"suggest_refactors","arguments":{
                "scope":"main.rs","language":"rust","min_score":760,"limit":20
            }}
        })
    )
    .expect("refactor request writes");
    stdin.flush().expect("refactor request flushes");
    let response = read_json_line(&mut stdout);
    drop(stdin);
    assert!(child.wait().expect("serve exits at EOF").success());

    let structured = &response["result"]["structuredContent"];
    assert_eq!(structured["total"], 1, "{response}");
    assert_eq!(structured["status"], "review_required");
    let visible: serde_json::Value = serde_json::from_str(
        response["result"]["content"][0]["text"]
            .as_str()
            .expect("visible response text"),
    )
    .expect("visible response JSON");
    assert_eq!(
        visible["cols"],
        serde_json::json!([
            "left",
            "right",
            "language",
            "score",
            "shared_callees",
            "candidate_id",
            "callers",
            "incoming_calls_count",
            "quality_checks"
        ])
    );
    assert!(visible["payload_tokens"].as_u64().is_some());
}

#[test]
fn status_bounds_large_coverage_output_and_reports_the_full_count() {
    let repository = TestDirectory::new("coverage-output-repo");
    let state = TestDirectory::new("coverage-output-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    let mut source = String::from("trait Service {}\n");
    for index in 0..80 {
        source.push_str(&format!(
            "fn noisy_{index}(service: &dyn Service) {{ service.call_{index}(); }}\n"
        ));
    }
    fs::write(repository.path().join("main.rs"), source).expect("write Rust fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(indexed.status.success());

    let request = serde_json::json!({
        "jsonrpc":"2.0",
        "id":1,
        "method":"tools/call",
        "params":{"name":"status","arguments":{"paths_or_scope":["main.rs"]}}
    });
    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    writeln!(child.stdin.as_mut().expect("stdin"), "{request}").expect("status writes");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("serve exits");
    assert!(output.status.success());
    let response: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("status response is JSON");
    let payload = &response["result"]["structuredContent"];
    assert_eq!(payload["coverage_gap_count"], 80);
    assert_eq!(payload["coverage_gaps_truncated"], true);
    assert!(
        payload["coverage_gaps"]
            .as_array()
            .expect("coverage gaps")
            .len()
            <= 8
    );
    assert!(
        payload["coverage"]["dynamic_dispatch"]
            .as_array()
            .expect("dynamic dispatch")
            .len()
            <= 8
    );
}

#[test]
fn status_limits_dynamic_dispatch_gaps_to_requested_paths() {
    let repository = TestDirectory::new("scoped-coverage-repo");
    let state = TestDirectory::new("scoped-coverage-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("target.ts"),
        b"export function target(service: Service) { service.targetCall(); }\n",
    )
    .expect("write target fixture");
    fs::write(
        repository.path().join("other.ts"),
        b"export function other(service: Service) { service.otherCall(); }\n",
    )
    .expect("write other fixture");
    git(repository.path(), &["add", "."]);
    git(repository.path(), &["commit", "-qm", "fixture"]);
    assert!(
        cli()
            .args(["index", "--root"])
            .arg(repository.path())
            .arg("--state")
            .arg(state.path())
            .arg("--json")
            .status()
            .expect("index executes")
            .success()
    );
    let request = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"status","arguments":{"paths_or_scope":["target.ts"]}}
    });
    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    writeln!(child.stdin.as_mut().expect("stdin"), "{request}").expect("status writes");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("serve exits");
    assert!(output.status.success());
    let response: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("status response is JSON");
    let payload = &response["result"]["structuredContent"];
    assert_eq!(payload["coverage_gap_count"], 1);
    assert_eq!(payload["coverage_gaps_truncated"], false);
    assert_eq!(payload["coverage_gaps"][0]["code"], "DYNAMIC_DISPATCH");
    assert!(
        payload["coverage_gaps"][0]["location"]
            .as_str()
            .expect("location")
            .starts_with("target.ts:")
    );
}

#[test]
fn watched_serve_refreshes_a_changed_tracked_file_without_restart() {
    let repository = TestDirectory::new("watch-repo");
    let state = TestDirectory::new("watch-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function oldTarget() { return 1; }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(indexed.status.success());
    let base: serde_json::Value =
        serde_json::from_slice(&indexed.stdout).expect("index emits JSON");

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .arg("--watch-root")
        .arg(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("watched serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));

    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":"oldTarget",
                "budget":1,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    )
    .expect("base orient request writes");
    stdin.flush().expect("base orient request flushes");
    let base_orient = read_json_line(&mut stdout);
    let old_handle = base_orient["result"]["structuredContent"]["next_handles"][0]
        .as_str()
        .expect("base orient emits expansion handle")
        .to_owned();

    fs::write(
        repository.path().join("main.ts"),
        b"export function newTarget() { return 2; }\n",
    )
    .expect("change tracked file after server start");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":2,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":"newTarget",
                "budget":800,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    )
    .expect("orient request writes");
    stdin.flush().expect("orient request flushes");
    let oriented = read_json_line(&mut stdout);
    let payload = &oriented["result"]["structuredContent"];
    assert_ne!(payload["snapshot"], base["snapshot"]);
    assert!(
        payload["compiled"]["packed"]["records"]
            .as_array()
            .expect("records array")
            .iter()
            .any(|record| record["path"] == "main.ts" && record["text"] == "newTarget")
    );

    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{"name":"status","arguments":{"paths_or_scope":["main.ts"]}}
        })
    )
    .expect("status request writes");
    stdin.flush().expect("status request flushes");
    let status = read_json_line(&mut stdout);
    assert_eq!(
        status["result"]["structuredContent"]["freshness"],
        "WATCHED"
    );
    assert_eq!(
        status["result"]["structuredContent"]["changed_paths"],
        serde_json::json!(["main.ts"])
    );

    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":4,
            "method":"tools/call",
            "params":{"name":"expand","arguments":{"handle":old_handle,"budget":800}}
        })
    )
    .expect("stale expand request writes");
    stdin.flush().expect("stale expand request flushes");
    let stale = read_json_line(&mut stdout);
    assert_eq!(stale["error"]["data"]["code"], "cgrx.handle_not_found");

    drop(stdin);
    assert!(child.wait().expect("serve exits at EOF").success());
}

#[test]
fn watched_suggest_refactors_refreshes_candidate_without_restart() {
    let repository = TestDirectory::new("watch-refactor-repo");
    let state = TestDirectory::new("watch-refactor-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    let initial = b"fn save(value: i32) {}\nfn first(input: i32) -> i32 { let prepared = input + 1; save(prepared); prepared }\nfn second(value: i32) -> i32 { let output = value + 9; save(output); output }\n";
    fs::write(repository.path().join("main.rs"), initial).expect("write initial fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);
    assert!(
        cli()
            .args(["index", "--root"])
            .arg(repository.path())
            .arg("--state")
            .arg(state.path())
            .arg("--json")
            .status()
            .expect("index executes")
            .success()
    );

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .arg("--watch-root")
        .arg(repository.path())
        .args(["--toolset", "full"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("watched serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let request = |id| {
        serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"suggest_refactors","arguments":{
                "scope":"main.rs","language":"rust","min_score":760,"limit":20
            }}
        })
    };

    writeln!(stdin, "{}", request(1)).expect("initial request writes");
    stdin.flush().expect("initial request flushes");
    let before = read_json_line(&mut stdout);
    let before = &before["result"]["structuredContent"];
    assert_eq!(before["total"], 1, "{before}");
    let first_candidate = before["candidates"][0]["id"]
        .as_str()
        .expect("initial candidate id")
        .to_owned();
    let first_snapshot = before["snapshot"].clone();

    fs::write(
        repository.path().join("main.rs"),
        b"fn save(value: i32) {}\nfn first(input: i32) -> i32 { let prepared = input + 1; save(prepared); prepared }\nfn second(mut value: i32) -> i32 { while value > 0 { value -= 1; } panic!(\"{}\", value); }\n",
    )
    .expect("break structural similarity");
    writeln!(stdin, "{}", request(2)).expect("changed request writes");
    stdin.flush().expect("changed request flushes");
    let changed = read_json_line(&mut stdout);
    let changed = &changed["result"]["structuredContent"];
    assert_ne!(changed["snapshot"], first_snapshot);
    assert_eq!(changed["total"], 0, "{changed}");

    fs::write(
        repository.path().join("main.rs"),
        b"fn save(value: i32) {}\nfn first(input: i32) -> i32 { let prepared = input + 1; save(prepared); prepared }\nfn second(value: i32) -> i32 { let output = value + 8; save(output); output }\n",
    )
    .expect("restore structural similarity");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "restore similarity"]);
    writeln!(stdin, "{}", request(3)).expect("committed request writes");
    stdin.flush().expect("committed request flushes");
    let committed_response = read_json_line(&mut stdout);
    assert!(
        committed_response.get("error").is_none(),
        "{committed_response}"
    );
    let committed = &committed_response["result"]["structuredContent"];
    assert_ne!(committed["snapshot"], first_snapshot);
    assert_eq!(committed["total"], 1, "{committed}");
    assert_ne!(committed["candidates"][0]["id"], first_candidate);

    drop(stdin);
    assert!(child.wait().expect("serve exits at EOF").success());
}

#[test]
fn serve_state_expands_real_revision_bound_evidence_once() {
    let repository = TestDirectory::new("expand-repo");
    let state = TestDirectory::new("expand-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function target() { return 42; }\n",
    )
    .expect("write fixture");
    fs::write(
        repository.path().join("other.ts"),
        b"export function targetHelper() { return 7; }\n",
    )
    .expect("write disconnected fixture");
    git(repository.path(), &["add", "main.ts", "other.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(
        indexed.status.success(),
        "{}",
        String::from_utf8_lossy(&indexed.stderr)
    );

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":"target",
                "budget":1,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    )
    .expect("orient request writes");
    stdin.flush().expect("orient request flushes");
    let oriented = read_json_line(&mut stdout);
    assert_eq!(
        oriented["result"]["structuredContent"]["compiled"]["packed"]["records"],
        serde_json::json!([])
    );
    let handle = oriented["result"]["structuredContent"]["next_handles"][0]
        .as_str()
        .expect("budget-limited orient emits a handle")
        .to_owned();

    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":2,
            "method":"tools/call",
            "params":{"name":"expand","arguments":{"handle":handle,"budget":800}}
        })
    )
    .expect("expand request writes");
    stdin.flush().expect("expand request flushes");
    let expanded = read_json_line(&mut stdout);
    assert_eq!(
        expanded["result"]["structuredContent"]["records"][0]["path"],
        "main.ts"
    );
    assert_eq!(
        expanded["result"]["structuredContent"]["records"][0]["text"],
        "target"
    );
    assert_eq!(
        expanded["result"]["structuredContent"]["next_handles"],
        serde_json::json!([])
    );
    assert_eq!(
        expanded["result"]["structuredContent"]["snapshot"],
        oriented["result"]["structuredContent"]["snapshot"]
    );

    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{"name":"expand","arguments":{"handle":handle,"budget":800}}
        })
    )
    .expect("reused expand request writes");
    stdin.flush().expect("reused expand request flushes");
    let reused = read_json_line(&mut stdout);
    assert_eq!(reused["error"]["code"], -32004);
    assert_eq!(reused["error"]["data"]["code"], "cgrx.handle_not_found");

    drop(stdin);
    assert!(child.wait().expect("serve exits at EOF").success());
}

#[test]
fn serve_state_reuses_orient_preparation_across_budgets() {
    let repository = TestDirectory::new("orient-cache-repo");
    let state = TestDirectory::new("orient-cache-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function cachedTarget() { return 42; }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(indexed.status.success());

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .env(
            "CGRX_SEMANTIC_RERANK_SOCKET",
            state.path().join("obsolete.sock"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let request = |id: u8, budget: u32| {
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":id,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":"cachedTarget",
                "budget":budget,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    };

    writeln!(stdin, "{}", request(1, 1)).expect("first orient writes");
    stdin.flush().expect("first orient flushes");
    let first = read_json_line(&mut stdout);
    assert_eq!(
        first["result"]["structuredContent"]["preparation_cache_hit"],
        false
    );

    writeln!(stdin, "{}", request(2, 800)).expect("second orient writes");
    stdin.flush().expect("second orient flushes");
    let second = read_json_line(&mut stdout);
    let payload = &second["result"]["structuredContent"];
    assert_eq!(payload["preparation_cache_hit"], true);
    assert!(payload.get("semantic_rerank").is_none());
    assert_eq!(
        payload["compiled"]["packed"]["records"][0]["path"],
        "main.ts"
    );
    assert_eq!(
        payload["compiled"]["packed"]["records"][0]["text"],
        "cachedTarget"
    );

    drop(stdin);
    assert!(child.wait().expect("serve exits at EOF").success());
}

#[test]
fn managed_serve_bootstraps_and_reuses_default_state() {
    let repository = TestDirectory::new("managed-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.rs"),
        b"pub fn managed_target() -> u8 { 1 }\n",
    )
    .expect("write fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let request = format!(
        "{}\n",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":"managed_target",
                "budget":800,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    );
    let first = cli()
        .args(["serve", "--root"])
        .arg(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(request.as_bytes())?;
            child.wait_with_output()
        })
        .expect("managed serve executes");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_response: serde_json::Value =
        serde_json::from_slice(&first.stdout).expect("managed response is JSON");
    assert_eq!(
        first_response["result"]["structuredContent"]["compiled"]["packed"]["records"][0]["text"],
        "managed_target"
    );
    let current = repository.path().join(".git/cgrx/managed/.cgrx/CURRENT");
    assert!(current.is_file(), "managed serve publishes default state");
    let generation = fs::read_to_string(&current).expect("read managed generation");

    let second = cli()
        .args(["serve", "--root"])
        .arg(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(request.as_bytes())?;
            child.wait_with_output()
        })
        .expect("managed serve restarts");
    assert!(second.status.success());
    assert_eq!(
        fs::read_to_string(current).expect("read reused generation"),
        generation,
        "restart reuses the published generation"
    );
}

#[test]
fn managed_serve_atomically_reindexes_after_git_head_changes() {
    let repository = TestDirectory::new("managed-head-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.rs"),
        b"pub fn old_target() {}\n",
    )
    .expect("write old fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "old fixture"]);

    let mut child = cli()
        .args(["serve", "--root"])
        .arg(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("managed serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let orient = |id: u8, task: &str| {
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":id,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":task,
                "budget":800,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    };
    writeln!(stdin, "{}", orient(1, "old_target")).expect("old request writes");
    stdin.flush().expect("old request flushes");
    let old = read_json_line(&mut stdout);
    let old_snapshot = old["result"]["structuredContent"]["snapshot"].clone();

    fs::write(
        repository.path().join("main.rs"),
        b"pub fn new_target() {}\n",
    )
    .expect("write new fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "new fixture"]);
    fs::write(
        repository.path().join("Panel.tsx"),
        b"export function HeadOverlayPanel() { return <aside />; }\n",
    )
    .expect("write post-HEAD untracked fixture");
    writeln!(stdin, "{}", orient(2, "new_target")).expect("new request writes");
    stdin.flush().expect("new request flushes");
    let new = read_json_line(&mut stdout);
    let payload = &new["result"]["structuredContent"];
    assert_ne!(payload["snapshot"], old_snapshot);
    assert!(
        payload["compiled"]["packed"]["records"]
            .as_array()
            .unwrap_or_else(|| panic!("managed reindex response has records: {new:#}"))
            .iter()
            .any(|record| record["path"] == "main.rs" && record["text"] == "new_target")
    );

    writeln!(stdin, "{}", orient(3, "HeadOverlayPanel")).expect("overlay request writes");
    stdin.flush().expect("overlay request flushes");
    let overlay = read_json_line(&mut stdout);
    assert!(
        overlay["result"]["structuredContent"]["compiled"]["packed"]["records"]
            .as_array()
            .unwrap_or_else(|| panic!("managed overlay response has records: {overlay:#}"))
            .iter()
            .any(|record| {
                record["path"] == "Panel.tsx" && record["text"] == "HeadOverlayPanel"
            }),
        "managed HEAD reindex restores the dirty overlay: {overlay:#}"
    );

    drop(stdin);
    assert!(child.wait().expect("managed serve exits").success());
}

#[test]
fn managed_serve_bootstraps_dirty_head_and_overlays_untracked_tsx() {
    let repository = TestDirectory::new("managed-dirty-repo");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.ts"),
        b"export function committedTarget() { return 1; }\n",
    )
    .expect("write committed fixture");
    git(repository.path(), &["add", "main.ts"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    fs::write(
        repository.path().join("main.ts"),
        b"export function dirtyTarget() { return 2; }\n",
    )
    .expect("write dirty tracked fixture");
    fs::write(
        repository.path().join("Panel.tsx"),
        b"export function UntrackedPanel() { return <section />; }\n",
    )
    .expect("write untracked TSX fixture");

    let mut child = cli()
        .args(["serve", "--root"])
        .arg(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("managed dirty serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let orient = |id: u8, task: &str| {
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":id,
            "method":"tools/call",
            "params":{"name":"orient","arguments":{
                "task":task,
                "budget":800,
                "mode":"BOUNDED",
                "scope":{"include":["**"],"exclude":[],"relation_kinds":["CALLS"],"max_depth":4}
            }}
        })
    };

    writeln!(stdin, "{}", orient(1, "dirtyTarget")).expect("dirty request writes");
    stdin.flush().expect("dirty request flushes");
    let dirty = read_json_line(&mut stdout);
    assert!(
        dirty["result"]["structuredContent"]["compiled"]["packed"]["records"]
            .as_array()
            .unwrap_or_else(|| panic!("dirty response has records: {dirty:#}"))
            .iter()
            .any(|record| record["path"] == "main.ts" && record["text"] == "dirtyTarget")
    );

    writeln!(stdin, "{}", orient(2, "UntrackedPanel")).expect("untracked request writes");
    stdin.flush().expect("untracked request flushes");
    let untracked = read_json_line(&mut stdout);
    assert!(
        untracked["result"]["structuredContent"]["compiled"]["packed"]["records"]
            .as_array()
            .unwrap_or_else(|| panic!("untracked response has records: {untracked:#}"))
            .iter()
            .any(|record| record["path"] == "Panel.tsx" && record["text"] == "UntrackedPanel"),
        "untracked TSX record is present: {untracked:#}"
    );

    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{"name":"status","arguments":{"paths_or_scope":["**"]}}
        })
    )
    .expect("status request writes");
    stdin.flush().expect("status request flushes");
    let status = read_json_line(&mut stdout);
    assert_eq!(
        status["result"]["structuredContent"]["freshness"],
        "WATCHED"
    );
    assert_eq!(
        status["result"]["structuredContent"]["changed_paths"],
        serde_json::json!(["Panel.tsx", "main.ts"])
    );

    drop(stdin);
    assert!(child.wait().expect("managed dirty serve exits").success());
}

#[test]
fn serve_exposes_real_search_graph_and_trace_path_tools() {
    let repository = TestDirectory::new("graph-tools-repo");
    let state = TestDirectory::new("graph-tools-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.rs"),
        b"fn target() {}\nfn middle() { target(); }\nfn top() { middle(); }\n",
    )
    .expect("write graph fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);
    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(indexed.status.success());

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"search_graph","arguments":{"query":"target","scope":{"relation_kinds":["CALLS"]},"limit":10}}
        })
    )
    .expect("search request writes");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"trace_path","arguments":{"symbol":"target","path":"main.rs","direction":"callers","depth":2,"scope":"main.rs","limit":10}}
        })
    )
    .expect("trace request writes");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"get_code_snippet","arguments":{"symbol":"target","path":"main.rs"}}
        })
    )
    .expect("snippet request writes");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"check_index_coverage","arguments":{"paths":["main.rs","missing.go"],"scopes":["*.rs"]}}
        })
    )
    .expect("coverage request writes");
    drop(stdin);

    let output = child.wait_with_output().expect("serve exits at EOF");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .expect("responses are UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("response is JSON"))
        .collect();
    let searched = &responses[0]["result"]["structuredContent"];
    assert_eq!(searched["matches"][0]["symbol"], "target");
    assert!(searched.get("proof").is_none());
    assert_eq!(searched["matches"][0]["callers"], 1);
    assert_eq!(searched["total"], 1);
    let traced = &responses[1]["result"]["structuredContent"];
    assert_eq!(traced["root"]["symbol"], "target");
    assert_eq!(traced["nodes"][0]["symbol"], "middle");
    assert_eq!(traced["nodes"][0]["hop"], 1);
    assert_eq!(traced["nodes"][1]["symbol"], "top");
    assert_eq!(traced["nodes"][1]["hop"], 2);
    let trace_visible: serde_json::Value = serde_json::from_str(
        responses[1]["result"]["content"][0]["text"]
            .as_str()
            .expect("trace visible text"),
    )
    .expect("trace visible JSON");
    assert_eq!(trace_visible["paths"], serde_json::json!(["main.rs"]));
    assert_eq!(
        trace_visible["cols"],
        serde_json::json!(["symbol", "path_id", "hop", "direction", "symbol_ref"])
    );
    assert_eq!(
        trace_visible["rows"][0],
        serde_json::json!(["middle", 0, 1, "callers", traced["nodes"][0]["symbol_ref"]])
    );
    assert!(traced["nodes"][0]["symbol_ref"].is_string());
    assert_eq!(
        traced["root"]["symbol_ref"],
        searched["matches"][0]["symbol_ref"]
    );
    let snippet = &responses[2];
    assert_eq!(
        snippet["result"]["structuredContent"]["source"],
        "fn target() {}"
    );
    let snippet_visible: serde_json::Value = serde_json::from_str(
        snippet["result"]["content"][0]["text"]
            .as_str()
            .expect("snippet visible text"),
    )
    .expect("snippet visible JSON");
    assert_eq!(snippet_visible["source"], "fn target() {}");
    assert!(snippet_visible["at"].as_str().unwrap().contains('@'));
    let coverage = &responses[3];
    assert_eq!(
        coverage["result"]["structuredContent"]["paths"][0]["status"],
        "indexed"
    );
    assert_eq!(
        coverage["result"]["structuredContent"]["paths"][1]["status"],
        "unknown"
    );
    let coverage_visible: serde_json::Value = serde_json::from_str(
        coverage["result"]["content"][0]["text"]
            .as_str()
            .expect("coverage visible text"),
    )
    .expect("coverage visible JSON");
    assert_eq!(
        coverage_visible["rows"][0],
        serde_json::json!(["main.rs", "indexed", 0])
    );
}

#[test]
fn watched_search_graph_refreshes_changed_symbols_without_restart() {
    let repository = TestDirectory::new("watched-graph-tools-repo");
    let state = TestDirectory::new("watched-graph-tools-state");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(
        repository.path().join("main.rs"),
        b"fn oldGraphSymbol() {}\n",
    )
    .expect("write base graph fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);
    let indexed = cli()
        .args(["index", "--root"])
        .arg(repository.path())
        .arg("--state")
        .arg(state.path())
        .arg("--json")
        .output()
        .expect("index executes");
    assert!(indexed.status.success());

    let mut child = cli()
        .args(["serve", "--state"])
        .arg(state.path())
        .arg("--watch-root")
        .arg(repository.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("watched serve starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"search_graph","arguments":{"query":"oldGraphSymbol"}}
        })
    )
    .expect("base search writes");
    stdin.flush().expect("base search flushes");
    let before = read_json_line(&mut stdout);
    assert_eq!(before["result"]["structuredContent"]["total"], 1);

    fs::write(
        repository.path().join("main.rs"),
        b"fn newGraphSymbol() {}\n",
    )
    .expect("change graph fixture");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"search_graph","arguments":{"query":"newGraphSymbol"}}
        })
    )
    .expect("refreshed search writes");
    stdin.flush().expect("refreshed search flushes");
    let after = read_json_line(&mut stdout);
    let payload = &after["result"]["structuredContent"];
    assert_eq!(payload["matches"][0]["symbol"], "newGraphSymbol");
    assert_eq!(payload["total"], 1);
    assert_ne!(
        payload["snapshot"],
        before["result"]["structuredContent"]["snapshot"]
    );

    drop(stdin);
    assert!(child.wait().expect("serve exits at EOF").success());
}

#[test]
fn configured_git_executable_supports_spaces_and_overrides_path() {
    let repository = TestDirectory::new("batched-git-bootstrap-repo");
    let wrapper = TestDirectory::new("batched-git-bootstrap-wrapper");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        fs::write(
            repository.path().join(name),
            format!("fn {}() {{}}\n", &name[..1]),
        )
        .expect("write source fixture");
    }
    git(repository.path(), &["add", "."]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("locate git");
    assert!(real_git.status.success());
    let real_git = String::from_utf8(real_git.stdout)
        .expect("git path is UTF-8")
        .trim()
        .to_owned();
    let log = wrapper.path().join("git.log");
    let script = wrapper.path().join("chosen git");
    fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GIT_WRAPPER_LOG\"\nexec \"$REAL_GIT\" \"$@\"\n",
    )
    .expect("write git wrapper");
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();
    fs::write(wrapper.path().join("git"), "#!/bin/sh\nexit 91\n").unwrap();
    fs::set_permissions(
        wrapper.path().join("git"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        wrapper.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let mut child = cli()
        .args(["serve", "--multi-repo"])
        .current_dir(repository.path())
        .env("PATH", path)
        .env("CGRX_GIT", &script)
        .env("REAL_GIT", real_git)
        .env("GIT_WRAPPER_LOG", &log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("serve starts");
    writeln!(child.stdin.as_mut().unwrap(), "{}", serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"status","arguments":{"repo":repository.path(),"paths_or_scope":["**"]}}
    })).unwrap();
    let output = child.wait_with_output().expect("serve exits at EOF");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(response.get("error").is_none(), "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    let trace = fs::read_to_string(log).expect("wrapper log exists");
    let cat_file_calls: Vec<_> = trace
        .lines()
        .filter(|line| line.starts_with("cat-file "))
        .collect();
    assert_eq!(cat_file_calls, ["cat-file --batch"]);
    assert!(trace.contains("rev-parse --show-toplevel"), "{trace}");
    assert!(trace.contains("status --porcelain=v2"), "{trace}");
}

#[test]
fn invalid_git_override_does_not_fall_back_to_path() {
    let repository = TestDirectory::new("invalid-git-override");
    git(repository.path(), &["init", "-q"]);
    let output = cli()
        .arg("serve")
        .current_dir(repository.path())
        .env("CGRX_GIT", repository.path().join("missing-executable"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success(), "invalid override must fail");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("No such file"),
        "{:?}",
        output
    );
}

#[test]
fn security_gate_accepts_security_specific_threshold_flags() {
    let repository = TestDirectory::new("security-gate-flags");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    fs::write(repository.path().join("main.rs"), "fn main() {}\n")
        .expect("write security gate fixture");
    git(repository.path(), &["add", "main.rs"]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let output = cli()
        .arg("check-gates")
        .args([
            "--gate",
            "security",
            "--format",
            "json",
            "--fail-on",
            "none",
            "--max-secret-findings",
            "10",
            "--max-dependency-findings",
            "10",
            "--max-license-findings",
            "10",
            "--allowlist-paths",
            "fixtures, tests",
            "--allowlist-licenses",
            "MIT, Apache-2.0",
            "--root",
        ])
        .arg(repository.path())
        .output()
        .expect("security gate executes");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("security gate returns JSON");
    assert_eq!(report["fail_on"], "none");
    assert_eq!(report["would_block"], false);
}

#[test]
fn fixture_clock_collision_preserves_independent_lifetimes() {
    let first = TestDirectory::with_nonce("same-clock-tick", 42);
    let second = TestDirectory::with_nonce("same-clock-tick", 42);
    assert_ne!(
        first.path(),
        second.path(),
        "clock timestamps are not unique IDs"
    );
    fs::write(first.path().join("git"), "first wrapper").unwrap();
    fs::write(second.path().join("git"), "second wrapper").unwrap();
    drop(first);
    assert_eq!(
        fs::read_to_string(second.path().join("git")).unwrap(),
        "second wrapper"
    );
}

#[test]
fn fixture_clock_parallel_allocations_are_unique() {
    let directories: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..16)
            .map(|_| scope.spawn(|| TestDirectory::with_nonce("parallel-same-clock", 42)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let paths: std::collections::BTreeSet<_> = directories.iter().map(|d| d.path()).collect();
    assert_eq!(paths.len(), 16);
}

#[test]
fn index_compiler_evidence_reports_observations_and_gaps() {
    let dir = TestDirectory::new("index-compiler-evidence");
    let root = dir.path().join("repo");
    let state = dir.path().join("state");
    let tools = dir.path().join("tools");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&tools).unwrap();
    fs::write(
        root.join("example.c"),
        "int compiler_example(void) { return 1; }",
    )
    .unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    for name in ["git", "python3"] {
        let path = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap();
        std::os::unix::fs::symlink(path.canonicalize().unwrap(), tools.join(name)).unwrap();
    }
    let index = |extra: &[&str], path: Option<&Path>| {
        let mut command = cli();
        command
            .args(["index", "--root"])
            .arg(&root)
            .arg("--state")
            .arg(&state)
            .arg("--json")
            .args(extra);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let default = index(&[], Some(&tools));
    assert!(default.get("compiler_evidence").is_none());
    let unavailable = index(&["--compiler-evidence", "example.c"], Some(&tools));
    assert_eq!(unavailable["snapshot"], default["snapshot"]);
    assert_eq!(unavailable["compiler_evidence"]["status"], "unavailable");
    assert_eq!(unavailable["compiler_evidence"]["backend"], "clangd");
    let missing = index(&["--compiler-evidence", "missing.c"], Some(&tools));
    assert_eq!(missing["compiler_evidence"]["status"], "inconclusive");
    if Command::new("clangd")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        let observed = index(&["--compiler-evidence", "example.c"], None);
        let evidence = &observed["compiler_evidence"];
        assert_eq!(evidence["status"], "observed", "{evidence}");
        assert_eq!(evidence["items"][0]["name"], "compiler_example");
    }
}
