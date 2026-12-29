use std::{fs, process::Command};

use cgrx_cli::Runtime;
use cgrx_core::{RelationKind, Scope};

#[test]
fn architecture_retains_bounded_external_import_sites() {
    let repo = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q"]);
    fs::write(
        repo.path().join("consumer.ts"),
        "import {run} from '@org/api' with {type: 'json'};\nimport {local} from './local';\n\
         export const result = run(local, '@org/decoy');\n",
    )
    .unwrap();
    fs::write(repo.path().join("local.ts"), "export const local = 1;\n").unwrap();
    fs::write(
        repo.path().join("consumer.py"),
        "from other.client import run\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=CGRX Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    Runtime::index(repo.path(), state.path()).unwrap();
    let runtime = Runtime::open(state.path()).unwrap();
    let scope = Scope {
        include: vec!["**".to_owned()],
        exclude: Vec::new(),
        relation_kinds: vec![RelationKind::Imports],
        max_depth: 0,
    };
    #[cfg(unix)]
    {
        let root = repo.path().canonicalize().unwrap();
        let manifest = root.join("package.json");
        let provider = || {
            runtime
                .get_architecture_for_repo(&scope, 1, 10, 0, Some(&root))
                .unwrap()["module_provider"]
                .clone()
        };
        assert_eq!(provider()["status"], "absent");
        fs::write(&manifest, r#"{"private":true}"#).unwrap();
        assert_eq!(provider()["status"], "absent");
        fs::write(
            &manifest,
            r#"{"name":"@org/api","scripts":{"x":"private marker"}}"#,
        )
        .unwrap();
        assert_eq!(
            provider(),
            serde_json::json!({"status":"found","language":"typescript","specifier":"@org/api","path":"package.json"})
        );
        fs::write(&manifest, r#"{"name":"@org/renamed"}"#).unwrap();
        assert_eq!(provider()["specifier"], "@org/renamed");
        for invalid in [
            r#"{"name":"@org/../api"}"#,
            r#"{"name":"secret! invalid"}"#,
            r#"["outside"]"#,
            r#"{"name":"duplicate","name":"other"}"#,
            "{",
        ] {
            fs::write(&manifest, invalid).unwrap();
            assert_eq!(provider(), serde_json::json!({"status":"invalid"}));
        }
        fs::write(&manifest, vec![b' '; 64 * 1024 + 1]).unwrap();
        assert_eq!(provider(), serde_json::json!({"status":"byte_limit"}));
        fs::remove_file(&manifest).unwrap();
        let outside = state.path().join("outside.json");
        fs::write(&outside, r#"{"name":"outside"}"#).unwrap();
        std::os::unix::fs::symlink(outside, &manifest).unwrap();
        assert_eq!(provider(), serde_json::json!({"status":"unavailable"}));

        fs::remove_file(&manifest).unwrap();
        fs::write(&manifest, r#"{"name":"@org/api"}"#).unwrap();
        let alias = state.path().canonicalize().unwrap().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let packet = runtime
            .get_architecture_for_repo(&scope, 1, 10, 0, Some(&alias))
            .unwrap();
        assert_eq!(packet["module_provider"]["status"], "unavailable");
    }
    let packet = runtime.get_architecture(&scope, 1, 10, 0).unwrap();
    let imports = packet["external_imports"].as_array().unwrap();
    assert_eq!(imports.len(), 2, "{imports:?}");
    assert_eq!(imports[0]["specifier"], "other.client");
    assert_eq!(imports[1]["specifier"], "@org/api");
    assert_eq!(imports[1]["path"], "consumer.ts");
    assert_eq!(imports[1]["span"]["start"], 0);
    assert_eq!(packet["external_imports_more"], false);
    let bounded = runtime.get_architecture(&scope, 1, 1, 0).unwrap();
    assert_eq!(bounded["external_imports"].as_array().unwrap().len(), 1);
    assert_eq!(bounded["external_imports_more"], true);
}
