use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cgrx_cli::Runtime;
use cgrx_core::{RelationKind, Scope};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "cgrx-{label}-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test directory");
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
            .success(),
        "git command failed: {args:?}"
    );
}

fn runtime() -> (TestDirectory, TestDirectory, Runtime) {
    let repository = TestDirectory::new("refactor-evidence-repository");
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "CGRX Test"]);
    let fixture = "function save(value: number) {}\nfunction first(input: number) { const prepared = input + 1; save(prepared); return prepared; }\nfunction second(value: number) { const output = value + 9; save(output); return output; }\nfunction useSecond() { return second(1); }\n".to_owned() + "function dynamic(callback: () => number) { return callback(); }
";
    fs::write(repository.path().join("service.ts"), fixture).expect("write fixture");
    git(repository.path(), &["add", "."]);
    git(repository.path(), &["commit", "-qm", "fixture"]);

    let state = TestDirectory::new("refactor-evidence-state");
    Runtime::index(repository.path(), state.path()).expect("index repository");
    let runtime = Runtime::open(state.path()).expect("open runtime");
    (repository, state, runtime)
}

fn matching_candidate(result: &serde_json::Value) -> &serde_json::Value {
    result["candidates"]
        .as_array()
        .expect("candidate array")
        .iter()
        .find(|candidate| {
            candidate["left"]["symbol"] == "first" && candidate["right"]["symbol"] == "second"
        })
        .expect("first/second candidate")
}

#[test]
fn similarity_keeps_proven_calls_and_coverage_gaps() {
    let (_repository, _state, runtime) = runtime();
    let result = runtime
        .suggest_refactors(
            &Scope {
                include: vec!["service.ts".to_owned()],
                exclude: Vec::new(),
                relation_kinds: vec![RelationKind::Calls],
                max_depth: 1,
            },
            Some("typescript"),
            760,
            20,
            0,
            0,
        )
        .expect("suggest refactors");
    assert_eq!(
        result["partial"], true,
        "fixture must retain its dispatch gap"
    );
    assert!(
        result["coverage_gaps"]
            .as_array()
            .is_some_and(|gaps| !gaps.is_empty()),
        "{result}"
    );

    let candidate = matching_candidate(&result);
    assert!(candidate["id"].as_str().unwrap().starts_with("refactor1."));
    assert_eq!(candidate["shared_callees"][0]["target"]["symbol"], "save");
    let call = &candidate["incoming_calls"][0];
    assert_eq!(call["source"]["symbol"], "useSecond");
    assert_eq!(call["target"]["symbol"], "second");
    assert_eq!(call["confidence"], "PROVEN");
    assert!(candidate.get("projection").is_none());
    assert!(candidate.get("strategies").is_none());
}
