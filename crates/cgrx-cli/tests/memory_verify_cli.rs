use std::fs;
use std::path::PathBuf;
use std::process::Command;

use cgrx_store::{MemoryProvenance, MemoryRecordInput, MemoryStore};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn verifies_existing_memory_without_repairing_or_creating_it() {
    let fixture = Fixture(
        std::env::temp_dir().join(format!("cgrx-memory-verify-cli-{}", std::process::id())),
    );
    fs::create_dir(&fixture.0).unwrap();
    let verify = || {
        Command::new(env!("CARGO_BIN_EXE_cgrx"))
            .current_dir(&fixture.0)
            .args(["memory", "verify", "--json"])
            .output()
            .unwrap()
    };

    let missing = verify();
    assert_eq!(missing.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("agent.mv2"), "{stderr}");
    assert!(!fixture.0.join(".cgrx").exists());

    MemoryStore::open_lexical(&fixture.0)
        .unwrap()
        .record(
            &MemoryRecordInput {
                fact: "Verified lessons stay in the worktree store.".into(),
                confidence: 900,
                provenance: MemoryProvenance {
                    repo: fixture.0.to_string_lossy().into_owned(),
                    rev: "fixture".into(),
                    path: "README.md".into(),
                    span: None,
                },
                valid_until_unix_nanos: None,
                privacy_tag: None,
            },
            1,
        )
        .unwrap();
    let path = fixture.0.join(".cgrx/memory/agent.mv2");
    let before = fs::read(&path).unwrap();
    let healthy = Command::new(env!("CARGO_BIN_EXE_cgrx"))
        .args(["memory", "verify", "--json", "--root"])
        .arg(&fixture.0)
        .output()
        .unwrap();
    assert!(healthy.status.success(), "{:?}", healthy);
    let report: serde_json::Value = serde_json::from_slice(&healthy.stdout).unwrap();
    assert_eq!(report["overall_status"], "passed");
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| { check["name"] == "LexIndexDecode" && check["status"] == "passed" })
    );
    assert_eq!(fs::read(&path).unwrap(), before);

    let damaged = b"incomplete memory file";
    fs::write(&path, damaged).unwrap();
    let broken = verify();
    assert_eq!(broken.status.code(), Some(2));
    assert_eq!(fs::read(&path).unwrap(), damaged);
}
