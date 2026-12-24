use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture(std::path::PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_fixture() -> Fixture {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "cgrx-PRIVATE_PATH-{}-{}-{unique}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    Fixture(dir.canonicalize().unwrap())
}

fn project_fixture() -> Fixture {
    let fixture = temp_fixture();
    let root = &fixture.0;
    fs::write(root.join("main.rs"), "fn graph_survives() {}\n").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec!["commit", "-qm", "fixture"],
    ] {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .current_dir(root)
            .env_remove("GIT_CONFIG_COUNT")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    fixture
}

fn check_attachment_failure(multi: bool, blocked: bool) {
    let fixture = project_fixture();
    let root = &fixture.0;
    if blocked {
        fs::create_dir(root.join(".cgrx")).unwrap();
        fs::write(root.join(".cgrx/memory"), "PRIVATE_STORE_VALUE").unwrap();
    }
    let log = root.join("usage.jsonl");
    let mut command = Command::new(env!("CARGO_BIN_EXE_cgrx"));
    command.args([
        "serve",
        "--mode",
        "classic",
        "--toolset",
        "full",
        "--response-profile",
        "full",
    ]);
    if multi {
        command.arg("--multi-repo");
    } else {
        command.arg("--root").arg(root);
    }
    let mut child = command
        .current_dir(root)
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("CGRX_TOOLSET")
        .env_remove("CGRX_RESPONSE_PROFILE")
        .env(
            "CGRX_MEMORY_EMBEDDINGS",
            if blocked {
                "off"
            } else {
                "PRIVATE_CONFIG_VALUE"
            },
        )
        .env("CGRX_USAGE_LOG", &log)
        .env("CGRX_RESOURCE_DIR", root.join("resources"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        ("memory_recall", json!({"repo":root})),
        (
            "search_graph",
            json!({"repo":root,"query":"graph_survives","limit":5}),
        ),
        ("memory_recall", json!({"repo":root})),
        (
            "prepare_task_context",
            if multi {
                json!({"repo":root,"task":"graph_survives"})
            } else {
                json!({"task":"graph_survives"})
            },
        ),
        (
            "prepare_change_plan",
            if multi {
                json!({"repo":root,"task":"graph_survives"})
            } else {
                json!({"task":"graph_survives"})
            },
        ),
    ];
    let mut input = child.stdin.take().unwrap();
    for (id, (name, arguments)) in requests.into_iter().enumerate() {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})).unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let responses: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 5, "{stdout}");
    let plan = &responses[4]["result"]["structuredContent"];
    assert_eq!(plan["memory_status"], "unavailable", "{plan}");
    assert_eq!(plan["candidates"][0]["symbol"], "graph_survives");
    assert_eq!(plan["memory"], json!([]));
    let packet = &responses[3]["result"]["structuredContent"];
    assert_eq!(packet["memory_status"], "unavailable", "{packet}");
    assert_eq!(packet["definitions"][0]["symbol"], "graph_survives");
    assert_eq!(packet["memory"], json!([]));
    for index in [0, 2] {
        let error = &responses[index]["error"];
        assert_eq!(error["data"]["code"], "cgrx.memory_unavailable", "{error}");
        assert_eq!(
            error["data"]["io_kind"],
            if blocked {
                "NotADirectory"
            } else {
                "InvalidInput"
            },
            "{error}"
        );
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("attachment failed"),
            "{error}"
        );
        let text = error.to_string();
        for private in [
            "PRIVATE_PATH",
            "PRIVATE_STORE_VALUE",
            "PRIVATE_CONFIG_VALUE",
        ] {
            assert!(!text.contains(private), "{text}");
        }
    }
    let graph = &responses[1];
    assert!(graph.get("error").is_none(), "{graph}");
    assert!(
        graph["result"].to_string().contains("graph_survives"),
        "{graph}"
    );
    let usage = fs::read_to_string(log).unwrap();
    if multi {
        let rows: Vec<Value> = usage
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(rows[3]["empty"], false);
        assert!(rows[3]["admission_us"].is_u64());
        assert!(rows[3]["partial"].is_boolean());
        assert!(rows[0]["empty"].is_null());
    }
    let stderr = String::from_utf8(output.stderr).unwrap();
    for private in [
        "PRIVATE_PATH",
        "PRIVATE_STORE_VALUE",
        "PRIVATE_CONFIG_VALUE",
        "graph_survives",
    ] {
        assert!(!usage.contains(private), "{usage}");
        assert!(!stderr.contains(private), "{stderr}");
    }
}

#[test]
fn shared_memory_recalls_repeated_failure_from_symptoms_and_isolates_project_notes() {
    for multi in [true, false] {
        let project = project_fixture();
        let data = temp_fixture();
        let data_dir = &data.0;
        let shared = "@shared";
        let mut command = Command::new(env!("CARGO_BIN_EXE_cgrx"));
        command.args([
            "serve",
            "--mode",
            "classic",
            "--toolset",
            "full",
            "--response-profile",
            "full",
        ]);
        if multi {
            command.arg("--multi-repo");
        } else {
            command.arg("--root").arg(&project.0);
        }
        let mut child = command
            .current_dir(&project.0)
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("CGRX_TOOLSET")
            .env_remove("CGRX_RESPONSE_PROFILE")
            .env_remove("CGRX_USAGE_LOG")
            .env("XDG_DATA_HOME", data_dir)
            .env("CGRX_MEMORY_EMBEDDINGS", "off")
            .env("CGRX_RESOURCE_DIR", project.0.join("resources"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let source = "7091b1f04381f668537cda96923cf73e0915eda6: journal_replay_reopens_frame_bounds_before_reading_history";
        // The query describes only the failure observed with the pending-journal fixture.
        let symptom = "Memvid cannot read record history after opening a snapshot with pending journal entries";
        let mut input = child.stdin.take().unwrap();
        for (id, (name, args)) in [
            ("memory_recall", json!({"repo":shared})),
            ("memory_record", json!({"repo":project.0,"fact":"Memvid record history private project note","confidence":900,"source_kind":"tool","source_ref":"private-project-check"})),
            ("memory_record", json!({"repo":shared,"fact":"Memvid record history with pending journal entries: reopen the replayed snapshot to refresh stale frame bounds, then verify every historical and pending record.","confidence":900,"memory_kind":"episodic","event_id":"journal-replay-regression","source_kind":"tool","source_ref":source})),
            ("memory_record", json!({"repo":shared,"fact":"Fix separate Memvid lexical query parsing","confidence":950,"memory_kind":"episodic","event_id":"other","source_kind":"tool","source_ref":"unrelated-control"})),
            ("memory_recall", json!({"repo":shared,"query":symptom,"limit":1,"memory_kind":"episodic"})),
            ("memory_recall", json!({"repo":project.0})),
            ("memory_recall", json!({"repo":shared})),
            ("memory_record", json!({"repo":shared,"fact":"Code evidence belongs to a project","confidence":900,"path":"main.rs"})),
            ("status", json!({"repo":shared})),
        ].into_iter().enumerate() {
            writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        }
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let replies: Vec<Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 9, "{stdout}");
        let result = |i: usize| {
            assert!(replies[i].get("error").is_none(), "{}", replies[i]);
            &replies[i]["result"]["structuredContent"]
        };
        assert_eq!(result(0)["results"], json!([]));
        assert_eq!(result(4)["results"][0]["id"], result(2)["record"]["id"]);
        assert_eq!(result(4)["results"][0]["source_ref"], source);
        assert!(
            result(4)["results"][0]["fact"]
                .as_str()
                .unwrap()
                .contains("reopen the replayed snapshot")
        );
        assert_eq!(result(5)["results"].as_array().unwrap().len(), 1);
        assert_eq!(result(5)["results"][0]["id"], result(1)["record"]["id"]);
        assert_eq!(result(6)["results"].as_array().unwrap().len(), 2);
        assert!(!result(6).to_string().contains("private-project-check"));
        assert_eq!(
            replies[7]["error"]["data"]["code"],
            "cgrx.invalid_arguments"
        );
        assert_eq!(
            replies[8]["error"]["data"]["code"],
            "cgrx.invalid_repository"
        );
        assert!(!data_dir.join("cgrx/shared-memory/.git").exists());
    }
}

#[test]
fn blocked_store_keeps_single_repo_graph_usable() {
    check_attachment_failure(false, true);
}
#[test]
fn blocked_store_keeps_multi_repo_graph_usable() {
    check_attachment_failure(true, true);
}
#[test]
fn invalid_configuration_keeps_single_repo_graph_usable() {
    check_attachment_failure(false, false);
}
#[test]
fn invalid_configuration_keeps_multi_repo_graph_usable() {
    check_attachment_failure(true, false);
}

#[test]
fn multi_repo_permission_guard_precedes_admission_and_redacts_unknown_tools() {
    let root = std::env::temp_dir().join(format!("cgrx-permission-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Fixture(root.canonicalize().unwrap());
    let root = &fixture.0;
    let resource = root.join("blocked-resources");
    fs::write(&resource, "blocked").unwrap();
    let log = root.join("usage.jsonl");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cgrx"))
        .args([
            "serve",
            "--multi-repo",
            "--mode",
            "classic",
            "--toolset",
            "minimal",
        ])
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("CGRX_TOOLSET")
        .env("CGRX_RESOURCE_DIR", resource)
        .env("CGRX_USAGE_LOG", &log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for (id, name) in ["PRIVATE_TOOL_SENTINEL", "memory_record", "status"]
        .into_iter()
        .enumerate()
    {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":{"repo":root.join("PRIVATE_REPO_SENTINEL"),"fact":"PRIVATE_FACT_SENTINEL"}}})).unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let responses: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 3);
    for response in &responses[..2] {
        assert_eq!(
            response["error"]["data"]["code"], "cgrx.tool_not_found",
            "{response}"
        );
    }
    assert_eq!(
        responses[2]["error"]["data"]["code"],
        "cgrx.resource_unavailable"
    );
    assert_eq!(responses[2]["error"]["data"]["request_started"], false);
    assert!(!root.join("PRIVATE_REPO_SENTINEL").exists());
    let usage = fs::read_to_string(log).unwrap();
    assert!(usage.contains("unknown"), "{usage}");
    for private in [
        "PRIVATE_TOOL_SENTINEL",
        "PRIVATE_REPO_SENTINEL",
        "PRIVATE_FACT_SENTINEL",
    ] {
        assert!(!usage.contains(private), "{usage}");
    }
}
