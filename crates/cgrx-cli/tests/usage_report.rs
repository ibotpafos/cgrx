use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn incomplete_and_conflicting_tasks_do_not_contribute_metrics() {
    let dir = tempfile::tempdir().unwrap();
    for (file, rows) in [
        (
            "a.jsonl",
            vec![
                (1, 0, "start", 10),
                (1, 2, "finish", 20),
                (2, 0, "start", 30),
            ],
        ),
        (
            "b.jsonl",
            vec![
                (2, 1, "finish", 50),
                (2, 1, "finish", 60),
                (3, 0, "start", 100),
                (3, 1, "finish", 90),
            ],
        ),
    ] {
        let mut file = std::fs::File::create(dir.path().join(file)).unwrap();
        for (id, sequence, kind, timestamp) in rows {
            writeln!(
                file,
                "{}",
                json!({
                    "event":"task_lifecycle","task_id":format!("{id:032x}"),
                    "sequence":sequence,"timestamp_ms":timestamp,"kind":kind
                })
            )
            .unwrap();
        }
    }
    let output = Command::new(env!("CARGO_BIN_EXE_cgrx"))
        .args(["usage-report", "--json", "--log-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["task_lifecycle"]["complete"], 0);
    assert_eq!(report["task_lifecycle"]["incomplete"], 3);
    assert_eq!(report["task_lifecycle"]["elapsed_ms"], 0);
}

#[test]
fn usage_event_rejects_free_text_before_opening_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("usage.jsonl");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cgrx"))
        .arg("usage-event")
        .arg("--log")
        .arg(&log)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(br#"{"event":"task_lifecycle","task_id":"0123456789abcdef0123456789abcdef","sequence":0,"timestamp_ms":1,"kind":"start","source":"private"}"#).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private"));
    assert!(!log.exists());
}

#[test]
fn task_events_report_only_explicit_metrics_and_deduplicate_replays() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("usage.jsonl");
    let task = "0123456789abcdef0123456789abcdef";
    let rows = [
        json!({"kind":"start"}),
        json!({"kind":"phase","phase":"context"}),
        json!({"kind":"phase","phase":"coding"}),
        json!({"kind":"phase","phase":"waiting"}),
        json!({"kind":"phase","phase":"verification"}),
        json!({"kind":"attempt","success":false,"input_tokens":19}),
        json!({"kind":"attempt","success":true,"output_tokens":5}),
        json!({"kind":"finish"}),
    ];
    let mut recorded = Vec::new();
    for (sequence, mut row) in rows.into_iter().enumerate() {
        row["event"] = json!("task_lifecycle");
        row["task_id"] = json!(task);
        row["sequence"] = json!(sequence);
        row["timestamp_ms"] = json!(100 + sequence * 10);
        let line = row.to_string();
        let mut child = Command::new(env!("CARGO_BIN_EXE_cgrx"))
            .arg("usage-event")
            .arg("--log")
            .arg(&log)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        recorded.push(line);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(log.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    writeln!(file, "{}", recorded[5]).unwrap();
    writeln!(file, r#"{{"event":"tool_call","timestamp_ms":1,"client":"test","session":"legacy","tool":"status","ok":true,"latency_us":5,"request_bytes":7,"response_bytes":9}}"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cgrx"))
        .args(["usage-report", "--json", "--log"])
        .arg(&log)
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["totals"]["calls"], 1);
    assert_eq!(
        report["task_lifecycle"],
        json!({
            "complete":1,"incomplete":0,"elapsed_ms":70,
            "phase_ms":{"context":10,"coding":10,"waiting":10,"verification":30},
            "attempts":2,"first_pass":{"successes":0,"observed":1},
            "input_tokens":{"total":19,"observed":1},
            "output_tokens":{"total":5,"observed":1}
        })
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains(task));
}
