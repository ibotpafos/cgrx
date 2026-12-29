//! Tests for runtime module.

#[cfg(test)]
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
use cgrx_core::{Hash32, Scope};

#[cfg(test)]
#[allow(unused_imports)]
use cgrx_languages::Span;

#[cfg(test)]
use super::scan_helpers::{rebuild_query_index, syntax_document};
#[cfg(test)]
use super::*;

#[cfg(test)]
fn rebuild_arcs(
    documents: &[StoredDocument],
    path_hashes: &BTreeMap<String, Hash32>,
    go_modules: &BTreeMap<String, String>,
) -> Vec<StoredArc> {
    rebuild_arcs_with_cargo(
        documents,
        path_hashes,
        go_modules,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

#[allow(unused_imports)]
use super::git_helpers::{git_bytes, git_text, store_writer_error};

#[cfg(test)]
mod proof_edge_tests {
    use super::*;
    #[test]
    fn swift_direct_proof_is_exact_and_never_falls_back_to_name_matching() {
        let source = b"func target() {}\nfunc caller() { target() }\n";
        let extracted = extract_path("src/main.swift", source).unwrap();
        let hashes = BTreeMap::from([(
            "src/main.swift".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        let arcs = rebuild_arcs(&extracted.documents, &hashes, &BTreeMap::new());
        assert_eq!(arcs.len(), 1);
        assert_eq!(arcs[0].kind, RelationKind::Calls);

        for case in ["missing", "caller", "target", "tag", "duplicate"] {
            let mut docs = extracted.documents.clone();
            let call = docs
                .iter_mut()
                .find(|document| document.provenance == "CALLS")
                .unwrap();
            match case {
                "missing" => call.ts_lexical_target = None,
                "caller" => call.ts_lexical_target.as_mut().unwrap().caller.start += 1,
                "target" => call.ts_lexical_target.as_mut().unwrap().target.start += 1,
                "tag" => call.semantic_tags.retain(|tag| tag != "SWIFT_EXACT_CALL"),
                "duplicate" => {
                    let target = docs
                        .iter()
                        .find(|document| {
                            document.provenance == "SYNTAX" && document.qualified_name == "target"
                        })
                        .unwrap()
                        .clone();
                    docs.push(target);
                }
                _ => unreachable!(),
            }
            assert!(
                rebuild_arcs(&docs, &hashes, &BTreeMap::new()).is_empty(),
                "{case}"
            );
        }

        let shadowed = b"func target() {}\nfunc caller() { let target = { }; target() }\n";
        let extracted = extract_path("src/main.swift", shadowed).unwrap();
        let hashes = BTreeMap::from([(
            "src/main.swift".to_owned(),
            Hash32(*blake3::hash(shadowed).as_bytes()),
        )]);
        assert!(rebuild_arcs(&extracted.documents, &hashes, &BTreeMap::new()).is_empty());
    }
    #[test]
    fn unreadable_config_presence_is_an_explicit_resolution_blocker() {
        let mut hashes = BTreeMap::new();
        let mut files = BTreeMap::new();
        let mut configs = BTreeMap::new();
        let marker = Hash32([9; 32]);
        store_ts_presence_blocker(
            "src/tsconfig.json",
            marker,
            &mut hashes,
            &mut files,
            &mut configs,
        );
        assert_eq!(hashes.get("src/tsconfig.json"), Some(&marker));
        assert!(!configs["src/tsconfig.json"].supported);
        assert!(files["src/tsconfig.json"].inventory_only);
        assert!(!ts_config_supported_for("src/main.ts", &configs));
    }

    #[test]
    fn rust_module_proof_missing_stale_or_duplicate_metadata_never_guesses() {
        let source = b"fn run() {} mod inner { fn run() {} fn caller() { self::run(); } }";
        let extracted = extract_path("main.rs", source).unwrap();
        let hashes = BTreeMap::from([(
            "main.rs".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        assert_eq!(
            rebuild_arcs(&extracted.documents, &hashes, &BTreeMap::new()).len(),
            1
        );
        for case in ["missing", "caller", "target", "tag", "duplicate"] {
            let mut docs = extracted.documents.clone();
            let call = docs
                .iter_mut()
                .find(|d| d.rust_module_target.is_some())
                .unwrap();
            match case {
                "missing" => call.rust_module_target = None,
                "caller" => call.rust_module_target.as_mut().unwrap().caller.start += 1,
                "target" => call.rust_module_target.as_mut().unwrap().target.start += 1,
                "tag" => call.semantic_tags.retain(|t| t != "RUST_MODULE_CALL"),
                "duplicate" => {
                    let span = call.rust_module_target.as_ref().unwrap().target;
                    let target = docs
                        .iter()
                        .find(|d| d.provenance == "SYNTAX" && d.span_start == span.start)
                        .unwrap()
                        .clone();
                    docs.push(target);
                }
                _ => unreachable!(),
            }
            assert!(
                rebuild_arcs(&docs, &hashes, &BTreeMap::new()).is_empty(),
                "{case}"
            );
        }
    }

    #[test]
    fn go_indexed_field_proof_requires_binding_identity_and_current_source_hash() {
        let source = b"package rate\ntype Shard struct{}\ntype Other struct{}\ntype Limiter struct{ shards [2]Shard }\nfunc (s *Shard) Run() {}\nfunc (s *Other) Run() {}\nfunc (l *Limiter) Allow() { shard := &l.shards[0]; shard.Run() }";
        let extracted = extract_path("rate.go", source).unwrap();
        let hashes = BTreeMap::from([(
            "rate.go".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        assert_eq!(
            rebuild_arcs(&extracted.documents, &hashes, &BTreeMap::new()).len(),
            1
        );
        for case in [
            "missing",
            "binding_missing",
            "tag",
            "caller",
            "owner",
            "target",
            "other_target",
            "collection",
            "statement",
            "binding",
            "initializer",
            "receiver",
            "hash",
            "duplicate",
        ] {
            let mut docs = extracted.documents.clone();
            let other_target = docs
                .iter()
                .find(|d| {
                    d.provenance == "SYNTAX"
                        && d.qualified_name == "Run"
                        && d.search_text.contains("*Other")
                })
                .map(|d| ByteRange::new(d.span_start, d.span_end))
                .unwrap();
            let call = docs
                .iter_mut()
                .find(|d| d.go_field_target.is_some())
                .unwrap();
            if case == "missing" {
                call.go_field_target = None;
            } else if case == "tag" {
                call.semantic_tags.retain(|t| t != "GO_INDEXED_FIELD_CALL");
            } else if case == "duplicate" {
                let span = call.go_field_target.as_ref().unwrap().target;
                let target = docs
                    .iter()
                    .find(|d| {
                        d.provenance == "SYNTAX"
                            && d.span_start == span.start
                            && d.span_end == span.end
                    })
                    .unwrap()
                    .clone();
                docs.push(target);
            } else {
                let call_start = call.span_start;
                let proof = call.go_field_target.as_mut().unwrap();
                match case {
                    "binding_missing" => proof.indexed_binding = None,
                    "caller" => proof.caller.start += 1,
                    "owner" => proof.receiver_type.start += 1,
                    "target" => proof.target.start += 1,
                    "other_target" => proof.target = other_target,
                    _ => {
                        let binding = proof.indexed_binding.as_mut().unwrap();
                        match case {
                            "collection" => binding.collection.start = 0,
                            "statement" => binding.statement.end = call_start,
                            "binding" => binding.binding.start += 1,
                            "initializer" => binding.initializer.start = binding.statement.start,
                            "receiver" => binding.receiver.start += 1,
                            "hash" => binding.source_hash = Hash32([9; 32]),
                            _ => unreachable!(),
                        }
                    }
                }
            }
            assert!(
                rebuild_arcs(&docs, &hashes, &BTreeMap::new()).is_empty(),
                "{case}"
            );
        }
        let stale = BTreeMap::from([("rate.go".to_owned(), Hash32([7; 32]))]);
        assert!(rebuild_arcs(&extracted.documents, &stale, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn rust_parameter_proof_requires_exact_identity_and_current_source_hash() {
        let source = b"#[derive(Default)] struct A; impl A { fn run(&self) {} } fn caller(value: &A) { value.run(); }";
        let extracted = extract_path("main.rs", source).unwrap();
        let hashes = BTreeMap::from([(
            "main.rs".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        let arcs = rebuild_arcs(&extracted.documents, &hashes, &BTreeMap::new());
        assert_eq!(
            arcs.iter()
                .filter(|arc| arc.kind == RelationKind::Calls)
                .count(),
            1
        );
        for case in [
            "missing",
            "caller",
            "target",
            "owner",
            "parameter",
            "binding",
            "type",
            "receiver",
            "impl",
            "hash",
            "tag",
            "duplicate",
        ] {
            let mut docs = extracted.documents.clone();
            let call = docs
                .iter_mut()
                .find(|d| d.rust_parameter_target.is_some())
                .unwrap();
            if case == "missing" {
                call.rust_parameter_target = None;
            } else if case == "tag" {
                call.semantic_tags.retain(|t| t != "RUST_PARAMETER_CALL");
            } else if case == "duplicate" {
                let span = call.rust_parameter_target.as_ref().unwrap().target;
                let target = docs
                    .iter()
                    .find(|d| {
                        d.provenance == "SYNTAX"
                            && d.span_start == span.start
                            && d.span_end == span.end
                    })
                    .unwrap()
                    .clone();
                docs.push(target);
            } else {
                let proof = call.rust_parameter_target.as_mut().unwrap();
                match case {
                    "caller" => proof.caller.start += 1,
                    "target" => proof.target.start += 1,
                    "owner" => proof.owner.start += 1,
                    "parameter" => proof.parameter.start = 0,
                    "binding" => proof.binding.end = proof.receiver_type.end,
                    "type" => proof.receiver_type.start = proof.binding.start,
                    "receiver" => proof.receiver.start += 1,
                    "impl" => proof.target_implementation.end = proof.target_implementation.start,
                    "hash" => proof.source_hash = Hash32([9; 32]),
                    _ => unreachable!(),
                }
            }
            assert!(
                rebuild_arcs(&docs, &hashes, &BTreeMap::new())
                    .iter()
                    .all(|arc| arc.kind != RelationKind::Calls),
                "{case}"
            );
        }
        let changed_hashes = BTreeMap::from([("main.rs".to_owned(), Hash32([7; 32]))]);
        assert!(
            rebuild_arcs(&extracted.documents, &changed_hashes, &BTreeMap::new())
                .iter()
                .all(|arc| arc.kind != RelationKind::Calls)
        );
    }

    #[test]
    fn rust_self_owner_proof_missing_or_stale_metadata_never_guesses() {
        let source = b"struct A; impl A { fn caller(&self) { self.run(); } fn run(&self) {} }";
        let extracted = extract_path("main.rs", source).unwrap();
        let hashes = BTreeMap::from([(
            "main.rs".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        assert_eq!(
            rebuild_arcs(&extracted.documents, &hashes, &BTreeMap::new()).len(),
            1
        );
        for case in [
            "missing",
            "caller",
            "target",
            "owner",
            "impl",
            "target_impl",
            "missing_target_impl",
            "tag",
        ] {
            let mut docs = extracted.documents.clone();
            let call = docs
                .iter_mut()
                .find(|d| d.rust_self_target.is_some())
                .unwrap();
            if case == "missing" {
                call.rust_self_target = None;
            } else if case == "tag" {
                call.semantic_tags.retain(|t| t != "RUST_SELF_CALL");
            } else {
                let proof = call.rust_self_target.as_mut().unwrap();
                match case {
                    "caller" => proof.caller.start += 1,
                    "target" => proof.target.start += 1,
                    "owner" => proof.owner.start += 1,
                    "impl" => proof.implementation.end = proof.implementation.start,
                    "target_impl" => proof.target_implementation.as_mut().unwrap().end = 0,
                    "missing_target_impl" => proof.target_implementation = None,
                    _ => unreachable!(),
                }
            }
            assert!(
                rebuild_arcs(&docs, &hashes, &BTreeMap::new()).is_empty(),
                "{case}"
            );
        }
    }

    use cgrx_core::Mode;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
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
            std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .expect("git executable")
                .success(),
            "git command failed: {args:?}"
        );
    }

    fn refresh_fixture(label: &str) -> (TestDirectory, TestDirectory, Runtime, StoredArc) {
        let repository = TestDirectory::new(label);
        git(repository.path(), &["init", "-q"]);
        git(
            repository.path(),
            &["config", "user.email", "test@example.invalid"],
        );
        git(repository.path(), &["config", "user.name", "CGRX Test"]);
        fs::write(
            repository.path().join("impl.rs"),
            b"fn implementation() {}\nfn contract() {}\n",
        )
        .expect("write implementation fixture");
        fs::write(
            repository.path().join("calls.rs"),
            b"fn target() {}\nfn caller() { target(); }\n",
        )
        .expect("write call fixture");
        git(repository.path(), &["add", "."]);
        git(repository.path(), &["commit", "-qm", "fixture"]);
        let state = TestDirectory::new(&format!("{label}-state"));
        Runtime::index(repository.path(), state.path()).expect("index repository");
        let mut runtime = Runtime::open(state.path()).expect("open runtime");
        let node_ids: Vec<_> = runtime
            .stored
            .documents
            .iter()
            .filter(|document| document.provenance == "SYNTAX" && document.path == "impl.rs")
            .map(|document| document.node_id)
            .collect();
        let preserved = StoredArc {
            source: node_ids[0],
            target: node_ids[1],
            kind: RelationKind::Implements,
            evidence: Some(EdgeEvidence {
                path: "impl.rs".to_owned(),
                span: ByteRange::new(0, 21),
                source_hash: runtime.stored.path_hashes["impl.rs"],
                resolver: ResolverClass::CompilerConfirmed,
                confidence: ConfidenceClass::Proven,
                assumptions: Vec::new(),
                counter_evidence: Vec::new(),
            }),
        };
        runtime.stored.arcs.push(preserved.clone());
        rebuild_query_index(&mut runtime.stored);
        (repository, state, runtime, preserved)
    }

    #[test]
    fn freshly_published_runtime_matches_verified_reopen() {
        let (repo, _state, _runtime, _) = refresh_fixture("fresh-open");
        let root = repo.path();
        fs::write(root.join("lib.ts"), "export function f() { return 1 }").unwrap();
        fs::write(
            root.join("ui.tsx"),
            "import { f } from './lib'; export function App(){ return <div>{f()}</div> }",
        )
        .unwrap();
        fs::write(root.join("bad.ts"), "function broken( {").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "typescript"]);
        let state = TestDirectory::new("fresh-open-index");
        let mut fresh =
            Runtime::index_and_open_committed_head(root, state.path(), None, None).unwrap();
        let mut reopened = Runtime::open(state.path()).unwrap();
        let mut reconstructed = Runtime::read_verified_index(state.path(), false).unwrap();
        normalize_stored(&mut reconstructed);
        let reconstructed = Runtime::from_verified_index(state.path(), reconstructed);
        assert_eq!(&*reopened.stored, &*reconstructed.stored);
        assert_eq!(&*fresh.stored, &*reopened.stored);
        fs::write(root.join("lib.ts"), "export function changed() {}").unwrap();
        assert!(fresh.refresh(root).unwrap());
        assert!(reopened.refresh(root).unwrap());
        assert_eq!(&*fresh.stored, &*reopened.stored);
    }

    #[test]
    fn oversized_history_keeps_changed_file_sites() {
        let (repo, _state, mut runtime, _) = refresh_fixture("review-sites");
        let path = repo.path().join("calls.rs");
        let body = "fn target() -> u32 { 1 }\ntrait Service { fn run(&self); }\nfn other(s: &dyn Service) { s.run(); }\n";
        fs::write(&path, body).unwrap();
        runtime.refresh(repo.path()).unwrap();
        let mut history = runtime.stored.clone();
        history
            .coverage
            .dynamic_dispatch
            .extend(std::iter::repeat_n(
                "elsewhere.rs:0-1".to_owned(),
                RuntimeConfig::default().max_documents,
            ));
        fs::write(path, body.replace("{ 1 }", "{ 222 }")).unwrap();
        runtime.refresh(repo.path()).unwrap();
        let baseline = risks::RiskBaseline::from_stored(&history, Some(&runtime.stored));
        let report = runtime.review_change(&baseline, repo.path(), 10).unwrap();
        assert_eq!(report["site_coverage"]["unchanged_dynamic"], 1, "{report}");
    }

    #[test]
    fn historical_review_prioritizes_changed_targets() {
        let (repo, _state, mut runtime, _) = refresh_fixture("review-priority");
        let root = repo.path();
        fs::write(
            root.join("impl.rs"),
            "fn other() {} fn consumer() { other(); }",
        )
        .unwrap();
        runtime.refresh(root).unwrap();
        let mut history = runtime.stored.clone();
        let calls: Vec<_> = history
            .arcs
            .iter()
            .filter(|e| e.kind == RelationKind::Calls)
            .cloned()
            .collect();
        assert_eq!(calls.len(), 2);
        let removed = &calls[1];
        let path = history
            .documents
            .iter()
            .find(|d| d.node_id == removed.target)
            .unwrap()
            .path
            .clone();
        history.arcs.extend(std::iter::repeat_n(
            calls[0].clone(),
            RuntimeConfig::default().max_edges,
        ));
        history.arcs.sort();
        rebuild_query_index(&mut history);
        fs::remove_file(root.join(path)).unwrap();
        runtime.refresh(root).unwrap();
        let baseline = risks::RiskBaseline::from_stored(&history, Some(&runtime.stored));
        let report = runtime.review_change(&baseline, root, 10).unwrap();
        assert_eq!(report["partial"], false, "{report}");
        assert_eq!(
            runtime.scan_risks(&baseline, root, 10).unwrap()["partial_reason"],
            "SCAN_BUDGET_EXCEEDED"
        );
    }

    #[test]
    fn review_charges_only_required_historical_edges() {
        let (repo, _state, mut runtime, _) = refresh_fixture("review-budget");
        let root = repo.path();
        let edge = runtime
            .stored
            .arcs
            .iter()
            .find(|edge| edge.kind == RelationKind::Calls)
            .unwrap()
            .clone();
        runtime.stored.arcs.extend(std::iter::repeat_n(
            edge,
            RuntimeConfig::default().max_edges + 1,
        ));
        rebuild_query_index(&mut runtime.stored);
        let baseline = runtime.risk_baseline();
        let report = runtime.review_change(&baseline, root, 10).unwrap();
        assert_eq!(report["partial"], false, "{report}");
        assert_eq!(
            runtime.scan_risks(&baseline, root, 10).unwrap()["partial_reason"],
            "SCAN_BUDGET_EXCEEDED"
        );

        fs::write(
            root.join("calls.rs"),
            b"fn target() { let x = 1; }\nfn caller() { target(); }\n",
        )
        .unwrap();
        runtime.refresh(root).unwrap();
        let report = runtime.review_change(&baseline, root, 10).unwrap();
        assert_eq!(report["changed_path_count"], 1);
        assert_eq!(report["partial"], false, "{report}");

        fs::remove_file(root.join("impl.rs")).unwrap();
        runtime.refresh(root).unwrap();
        let report = runtime.review_change(&baseline, root, 10).unwrap();
        assert_eq!(report["partial"], false, "{report}");

        fs::remove_file(root.join("calls.rs")).unwrap();
        runtime.refresh(root).unwrap();
        let report = runtime.review_change(&baseline, root, 10).unwrap();
        assert_eq!(report["partial_reason"], "SCAN_BUDGET_EXCEEDED");
    }

    #[test]
    fn large_missing_import_set_detects_one_new_ignored_file() {
        let (repo, _state, mut runtime, _) = refresh_fixture("many-imports");
        let root = repo.path();
        fs::write(root.join(".gitignore"), "lib/\n").unwrap();
        let imports = (0..1000)
            .map(|i| format!("import {{ f{i} }} from './lib/worker{i}';\n"))
            .collect::<String>();
        fs::write(root.join("main.ts"), imports).unwrap();
        runtime.refresh(root).unwrap();
        runtime.refresh(root).unwrap();
        assert!(!runtime.refresh(root).unwrap());
        fs::create_dir(root.join("lib")).unwrap();
        fs::write(root.join("lib/worker899.ts"), "export function f899() {}").unwrap();
        runtime.refresh(root).unwrap();
        assert!(runtime.stored.ts_files["lib/worker899.ts"].inventory_only);
    }

    #[test]
    fn rust_body_refresh_matches_full_rebuild_and_preserves_pinned_evidence() {
        use super::scan_helpers::FULL_REBUILDS;

        let (repo, state, _, _) = refresh_fixture("rust-body-delta");
        let root = repo.path();
        let path = root.join("calls.rs");
        let mut runtime = Runtime::open(state.path()).unwrap();
        fs::write(
            &path,
            "fn target() { let _ = 1; }\nfn caller() { target(); }\n",
        )
        .unwrap();
        assert!(runtime.refresh(root).unwrap());
        let pinned = runtime.pin_graph();
        let old_hash = pinned.stored.path_hashes["calls.rs"];

        for (source, full) in [
            (
                "fn target() { let _ = 2; }\nfn caller() { target(); }\n",
                false,
            ),
            (
                "fn target() { let _ = 3; }\nfn caller() { target(); }\n",
                false,
            ),
            (
                "fn renamed() { let _ = 3; }\nfn caller() { target(); }\n",
                true,
            ),
        ] {
            fs::write(&path, source).unwrap();
            FULL_REBUILDS.set(0);
            assert!(runtime.refresh(root).unwrap());
            assert_eq!(FULL_REBUILDS.get(), usize::from(full));
            let mut reference = Runtime::open(state.path()).unwrap();
            reference.stored.native_overlay = false;
            FULL_REBUILDS.set(0);
            assert!(reference.refresh(root).unwrap());
            assert_eq!(FULL_REBUILDS.get(), 1);
            assert_eq!(*runtime.stored, *reference.stored);
            assert!(pinned.stored.arcs.iter().any(|arc| {
                arc.kind == RelationKind::Calls
                    && arc.evidence.as_ref().is_some_and(|evidence| {
                        evidence.path == "calls.rs" && evidence.source_hash == old_hash
                    })
            }));
        }
    }

    #[test]
    fn ts_delta_matches_complete_refresh_across_reexports_and_reverts() {
        use super::scan_helpers::FULL_REBUILDS;
        let (repo, state, mut runtime, _) = refresh_fixture("ts-delta");
        let root = repo.path();
        let leaf = root.join("leaf.ts");
        let initial = "export function work(){return 1}";
        fs::write(&leaf, initial).unwrap();
        fs::write(root.join("bridge.ts"), "export {work} from './leaf'").unwrap();
        fs::write(
            root.join("alias.ts"),
            "import {work as local} from './bridge'; export {local as alias}",
        )
        .unwrap();
        fs::write(
            root.join("consumer.ts"),
            "import {alias} from './alias'; export function call(){alias()}",
        )
        .unwrap();
        fs::write(
            root.join("client.ts"),
            "import {work} from './bridge'; export function use(){work()}",
        )
        .unwrap();
        fs::write(
            root.join("other.ts"),
            "function other(){} function stay(){other()}",
        )
        .unwrap();
        runtime.refresh(root).unwrap();
        let check = |runtime: &mut Runtime, full| {
            FULL_REBUILDS.set(0);
            assert!(runtime.refresh(root).unwrap());
            assert_eq!(FULL_REBUILDS.get(), usize::from(full));
            let mut reference = Runtime::open(state.path()).unwrap();
            reference.refresh(root).unwrap();
            assert_eq!(*runtime.stored, *reference.stored);
        };
        let pinned = runtime.pin_graph();
        for source in [
            "export function work(){return 2}",
            "export function gone(){return 2}",
            "export function work(){return helper()} function helper(){}",
            initial,
        ] {
            fs::write(&leaf, source).unwrap();
            check(&mut runtime, false);
        }
        assert_eq!(pinned.snapshot(), runtime.snapshot());
        fs::remove_file(leaf).unwrap();
        check(&mut runtime, true);
    }

    #[test]
    fn ts_delta_reuses_module_paths_but_rechecks_changed_exports() {
        use super::ts_helpers::MODULE_EXPANSIONS;
        let (repo, state, mut runtime, _) = refresh_fixture("ts-delta-paths");
        let root = repo.path();
        let leaf = root.join("leaf.ts");
        let initial = "export function work(){} export function stay(){}";
        fs::write(&leaf, initial).unwrap();
        fs::write(
            root.join("client.ts"),
            "import {work,stay} from './leaf'; export function use(){work();stay()}",
        )
        .unwrap();
        runtime.refresh(root).unwrap();
        fs::write(&leaf, initial.replace("work", "gone")).unwrap();
        runtime.refresh(root).unwrap();
        MODULE_EXPANSIONS.set(0);
        fs::write(&leaf, initial).unwrap();
        assert!(runtime.refresh(root).unwrap());
        assert_eq!(MODULE_EXPANSIONS.get(), 0);
        let mut reference = Runtime::open(state.path()).unwrap();
        reference.refresh(root).unwrap();
        assert_eq!(*runtime.stored, *reference.stored);
    }

    #[test]
    fn ts_delta_rechecks_missing_probes_without_reexpanding_unchanged_imports() {
        use super::ts_helpers::INVENTORY_BUILDS;
        let (repo, state, mut runtime, _) = refresh_fixture("ts-delta-probes");
        let root = repo.path();
        fs::write(root.join(".gitignore"), "ignored.ts\n").unwrap();
        let path = root.join("main.ts");
        let code = "import {run} from './ignored'; export function use(){run(1)}";
        fs::write(&path, code).unwrap();
        runtime.refresh(root).unwrap();
        runtime.refresh(root).unwrap();
        INVENTORY_BUILDS.set(0);
        fs::write(&path, code.replace("run(1)", "run(2)")).unwrap();
        assert!(runtime.refresh(root).unwrap());
        assert_eq!(INVENTORY_BUILDS.get(), 0);
        fs::write(root.join("ignored.ts"), "export function run(){}").unwrap();
        fs::write(&path, code).unwrap();
        runtime.refresh(root).unwrap();
        assert!(runtime.stored.ts_files["ignored.ts"].inventory_only);
        let mut reference = Runtime::open(state.path()).unwrap();
        reference.refresh(root).unwrap();
        assert_eq!(*runtime.stored, *reference.stored);
    }

    #[test]
    fn ts_delta_batches_alias_changes_and_falls_back_on_config_changes() {
        use super::scan_helpers::FULL_REBUILDS;
        let (repo, state, mut runtime, _) = refresh_fixture("ts-delta-alias");
        let root = repo.path();
        let config = root.join("tsconfig.json");
        fs::write(&config, r#"{"compilerOptions":{"paths":{"@/*":["./*"]}}}"#).unwrap();
        let a = root.join("a.ts");
        let b = root.join("b.ts");
        let caller = root.join("caller.ts");
        fs::write(&a, "export function one(){return 1}").unwrap();
        fs::write(&b, "export function two(){return 2}").unwrap();
        fs::write(
            &caller,
            "import {one} from '@/a'; export function use(){one()}",
        )
        .unwrap();
        runtime.refresh(root).unwrap();
        let compare = |runtime: &mut Runtime, full| {
            FULL_REBUILDS.set(0);
            assert!(runtime.refresh(root).unwrap());
            assert_eq!(FULL_REBUILDS.get(), usize::from(full));
            let mut reference = Runtime::open(state.path()).unwrap();
            reference.refresh(root).unwrap();
            assert_eq!(*runtime.stored, *reference.stored);
        };
        fs::write(&a, "export function renamed(){return 3}").unwrap();
        fs::write(&b, "export function two(){return 4}").unwrap();
        compare(&mut runtime, false);
        fs::write(
            &caller,
            "import {two} from '@/b'; export function use(){two()}",
        )
        .unwrap();
        compare(&mut runtime, false);
        fs::write(&config, "{}").unwrap();
        compare(&mut runtime, true);
    }

    #[test]
    fn warm_ts_refresh_reuses_candidates_but_observes_ignored_paths_and_edits() {
        use super::ts_helpers::INVENTORY_BUILDS;
        let (repo, _state, mut runtime, _) = refresh_fixture("warm-ts");
        let root = repo.path();
        fs::write(root.join(".gitignore"), "lib/\n").unwrap();
        fs::write(
            root.join("main.ts"),
            "import { run } from './lib/worker'; export function call(){run()}",
        )
        .unwrap();
        runtime.refresh(root).unwrap();
        runtime.refresh(root).unwrap();
        INVENTORY_BUILDS.with(|n| n.set(0));
        assert!(!runtime.refresh(root).unwrap());
        assert_eq!(INVENTORY_BUILDS.with(|n| n.get()), 0);
        fs::create_dir(root.join("lib")).unwrap();
        let worker = root.join("lib/worker.ts");
        fs::write(&worker, "export function run() {}").unwrap();
        runtime.refresh(root).unwrap();
        assert!(runtime.stored.ts_files["lib/worker.ts"].inventory_only);
        runtime.refresh(root).unwrap();
        let prior = runtime.stored.path_hashes["lib/worker.ts"];
        fs::write(&worker, "export function new() {}").unwrap();
        runtime.refresh(root).unwrap();
        assert_ne!(runtime.stored.path_hashes["lib/worker.ts"], prior);
        runtime.refresh(root).unwrap();
        fs::remove_file(worker).unwrap();
        runtime.refresh(root).unwrap();
        assert!(!runtime.stored.ts_files.contains_key("lib/worker.ts"));
    }

    #[test]
    fn private_status_index_tracks_changes_without_writing_the_real_index() {
        let (repo, _state, mut runtime, _) = refresh_fixture("private-status");
        let root = repo.path().canonicalize().unwrap();
        let index = root.join(".git/index");
        let compare = |runtime: &Runtime| {
            let before = fs::read(&index).unwrap();
            let expected = git_bytes(
                &root,
                &[
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "--no-ahead-behind",
                    "-z",
                    "--untracked-files=normal",
                    "--no-renames",
                    "--",
                ],
            )
            .unwrap();
            let actual = runtime.worktree_status(&root).unwrap();
            assert_eq!(
                refresh_status(&actual).unwrap(),
                refresh_status(&expected).unwrap()
            );
            assert_eq!(before, fs::read(&index).unwrap());
        };
        compare(&runtime);
        assert!(runtime.status_index.lock().unwrap().is_none());
        for i in 0..900 {
            fs::write(root.join(format!("tracked-{i:04}.txt")), "data").unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "many paths"]);
        compare(&runtime);
        let private = || {
            runtime
                .status_index
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .path()
        };
        let first = private();
        assert!(first.is_file());
        fs::write(root.join("new.rs"), "fn added() {}\n").unwrap();
        fs::write(root.join("calls.rs"), "fn edited() {}\n").unwrap();
        compare(&runtime);
        fs::write(root.join(".gitignore"), "new.rs\n").unwrap();
        compare(&runtime);
        fs::remove_file(root.join(".gitignore")).unwrap();
        compare(&runtime);
        assert_eq!(private(), first);
        git(&root, &["add", "new.rs", "calls.rs"]);
        compare(&runtime);
        assert_ne!(private(), first);
        assert!(!first.exists());
        fs::remove_file(root.join("new.rs")).unwrap();
        compare(&runtime);
        fs::remove_file(private()).unwrap();
        compare(&runtime);
        git(&root, &["commit", "-qm", "advance"]);
        compare(&runtime);
        assert_eq!(
            runtime.refresh(&root).unwrap_err().code(),
            "revision_changed"
        );
    }

    #[test]
    fn lexical_pages_are_bounded_and_tied_to_one_publication() {
        let (repo, _state, mut runtime, _) = refresh_fixture("lexical-cache");
        let search = |runtime: &Runtime, offset| {
            runtime
                .search_graph_page("target", &proof_scope(), 1, offset, None, false)
                .unwrap()
        };
        let first = search(&runtime, 0);
        assert_eq!(first["matches"][0]["symbol"], "target");
        assert_eq!(search(&runtime, 0), first);
        assert_eq!(runtime.search_pages.read().unwrap().len(), 1);
        runtime
            .search_graph_page("/api/example", &proof_scope(), 1, 0, None, true)
            .unwrap();
        let changed_options = runtime
            .search_graph_page("target", &proof_scope(), 1, 0, Some("python"), false)
            .unwrap();
        assert_eq!(changed_options["matches"], json!([]));
        for offset in 1..12 {
            assert_eq!(search(&runtime, offset)["matches"], json!([]));
        }
        assert_eq!(runtime.search_pages.read().unwrap().len(), 8);
        assert_eq!(search(&runtime, 0), first);
        fs::write(repo.path().join("calls.rs"), "fn updated_target() {}\n").unwrap();
        runtime.refresh(repo.path()).unwrap();
        assert_eq!(
            search(&runtime, 0)["matches"][0]["symbol"],
            "updated_target"
        );
        assert_eq!(runtime.search_pages.read().unwrap().len(), 1);
    }

    #[test]
    fn published_graph_survives_failed_and_successful_refreshes() {
        let (repo, state, mut runtime, _) = refresh_fixture("shared-graph");
        runtime.refresh(repo.path()).unwrap();
        let pin = runtime.pin_graph();
        let reader = runtime.graph_publication();
        assert!(pin.same_publication(&reader.pin().unwrap()));
        assert!(!runtime.refresh(repo.path()).unwrap());
        assert!(pin.same_publication(&runtime.pin_graph()));
        assert!(pin.same_publication(&reader.pin().unwrap()));
        let path = repo.path().join("calls.rs");
        let blocked = repo.path().join("impl.rs");
        fs::write(&path, "fn replacement() {}\n").unwrap();
        fs::remove_file(&blocked).unwrap();
        std::os::unix::fs::symlink(state.path(), &blocked).unwrap();
        assert_eq!(
            runtime.refresh(repo.path()).unwrap_err().code(),
            "source_read"
        );
        assert!(pin.same_publication(&runtime.pin_graph()));
        fs::remove_file(&blocked).unwrap();
        fs::write(&blocked, "fn implementation() {}\nfn contract() {}\n").unwrap();
        assert!(runtime.refresh(repo.path()).unwrap());
        let updated = runtime.pin_graph();
        assert!(updated.same_publication(&reader.pin().unwrap()));
        assert!(!pin.same_publication(&updated));
        assert_ne!(pin.snapshot(), updated.snapshot());
        assert!(
            pin.stored
                .documents
                .iter()
                .any(|d| d.path == "calls.rs" && d.text.contains("caller"))
        );
        assert!(
            updated
                .stored
                .documents
                .iter()
                .any(|d| d.path == "calls.rs" && d.text.contains("replacement"))
        );
        assert!(!runtime.refresh(repo.path()).unwrap());
        assert!(updated.same_publication(&runtime.pin_graph()));
        git(repo.path(), &["add", "calls.rs"]);
        git(repo.path(), &["commit", "-qm", "replacement"]);
        Runtime::index_committed_head(repo.path(), state.path()).unwrap();
        let mut next = Runtime::open(state.path()).unwrap();
        next.refresh(repo.path()).unwrap();
        runtime.install_refreshed(next);
        assert!(runtime.pin_graph().same_publication(&reader.pin().unwrap()));
        assert_ne!(
            updated.snapshot().repo_revision,
            runtime.snapshot().repo_revision
        );
    }

    #[test]
    fn cached_orientation_matches_streaming_after_edits_deletes_and_restore() {
        let (repo, _state, mut runtime, _) = refresh_fixture("cached-orientation");
        let path = repo.path().join("calls.rs");
        for source in [
            Some("fn target() { let _ = \"oldneedle\"; }\nfn caller() { target(); }\n"),
            Some("fn target() { let _ = \"newneedle\"; }\nfn caller() { target(); }\n"),
            None,
            Some("fn replacement() { let _ = \"newneedle\"; }\n"),
        ] {
            match source {
                Some(source) => fs::write(&path, source).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
            runtime.refresh(repo.path()).unwrap();
            for include in [vec!["**".to_owned()], vec!["calls.rs".to_owned()]] {
                for task in ["oldneedle", "newneedle", "caller", "missing"] {
                    let request = QueryRequest {
                        task: task.into(),
                        scope: Scope {
                            include: include.clone(),
                            exclude: vec![],
                            relation_kinds: vec![RelationKind::Calls],
                            max_depth: 1,
                        },
                        mode: Mode::Bounded,
                        token_budget: 800,
                    };
                    runtime.bm25_cache = Bm25Cache::new(0);
                    let expected = runtime.orient(request.clone()).unwrap();
                    runtime.bm25_cache = Bm25Cache::default();
                    for _ in 0..2 {
                        assert_eq!(runtime.orient(request.clone()).unwrap(), expected);
                    }
                }
            }
            // Leave populated entries in place across the next watched edit.
            runtime
                .orient(QueryRequest {
                    task: "needle".into(),
                    scope: proof_scope(),
                    mode: Mode::Bounded,
                    token_budget: 800,
                })
                .unwrap();
        }
    }

    #[test]
    fn python_named_callback_without_proof_has_a_gap_at_its_own_callsite() {
        let (repo, state, _, _) = refresh_fixture("python-callback-gap");
        let source = "def helper(): return 1\ndef invoke(callback): return callback() + helper()\n";
        fs::write(repo.path().join("callbacks.py"), source).unwrap();
        git(repo.path(), &["add", "callbacks.py"]);
        git(repo.path(), &["commit", "-qm", "callback fixture"]);
        Runtime::index(repo.path(), state.path()).unwrap();
        let runtime = Runtime::open(state.path()).unwrap();
        let callback = source.find("callback()").unwrap();
        let helper = source.rfind("helper()").unwrap();
        assert!(runtime.stored.coverage.dynamic_dispatch.contains(&format!(
            "callbacks.py:{callback}-{}",
            callback + "callback()".len()
        )));
        assert!(!runtime.stored.coverage.dynamic_dispatch.contains(&format!(
            "callbacks.py:{helper}-{}",
            helper + "helper()".len()
        )));
        assert!(runtime.stored.arcs.iter().any(|arc| {
            arc.kind == RelationKind::Calls
                && arc.evidence.as_ref().is_some_and(|proof| {
                    proof.path == "callbacks.py"
                        && proof.span == ByteRange::new(helper, helper + "helper()".len())
                        && proof.is_definitive()
                })
        }));
    }

    #[test]
    fn python_parameter_shadowing_refreshes_proof_and_gap_together() {
        let (repo, state, _, _) = refresh_fixture("python-callback-shadow-gap");
        let original = "def helper(): return 1\ndef invoke(): return helper()\n";
        fs::write(repo.path().join("callbacks.py"), original).unwrap();
        git(repo.path(), &["add", "callbacks.py"]);
        git(repo.path(), &["commit", "-qm", "known call fixture"]);
        Runtime::index(repo.path(), state.path()).unwrap();
        let mut runtime = Runtime::open(state.path()).unwrap();
        let count = |runtime: &Runtime| {
            runtime
                .stored
                .arcs
                .iter()
                .filter(|arc| {
                    arc.kind == RelationKind::Calls
                        && arc.evidence.as_ref().is_some_and(|proof| {
                            proof.path == "callbacks.py" && proof.is_definitive()
                        })
                })
                .count()
        };
        assert_eq!(count(&runtime), 1);
        let shadowed = "def helper(): return 1\ndef invoke(helper): return helper()\n";
        fs::write(repo.path().join("callbacks.py"), shadowed).unwrap();
        assert!(runtime.refresh(repo.path()).unwrap());
        assert_eq!(count(&runtime), 0);
        let site = shadowed.rfind("helper()").unwrap();
        assert!(
            runtime
                .stored
                .coverage
                .dynamic_dispatch
                .contains(&format!("callbacks.py:{site}-{}", site + "helper()".len()))
        );
        fs::write(repo.path().join("callbacks.py"), original).unwrap();
        assert!(runtime.refresh(repo.path()).unwrap());
        assert_eq!(count(&runtime), 1);
        assert!(
            !runtime
                .stored
                .coverage
                .dynamic_dispatch
                .iter()
                .any(|location| location.starts_with("callbacks.py:"))
        );
    }

    #[test]
    fn symbol_reference_rejects_colliding_identity_even_with_a_unique_name() {
        let (_repository, _state, mut runtime, _) = refresh_fixture("symbol-ref-node-collision");
        let snippet = runtime
            .get_code_snippet("target", Some("calls.rs"))
            .unwrap();
        let reference = snippet["symbol_ref"].as_str().unwrap();
        let selector =
            cgrx_core::SymbolSelector::new("target", Some("calls.rs")).with_ref(reference);
        let mut collision = runtime
            .stored
            .documents
            .iter()
            .find(|document| document.provenance == "SYNTAX" && document.qualified_name == "target")
            .unwrap()
            .clone();
        collision.qualified_name = "collision".into();
        collision.path = "impl.rs".into();
        runtime.stored.documents.push(collision);
        runtime.stored.query_index = Default::default();
        for indexed in [false, true] {
            if indexed {
                rebuild_query_index(&mut runtime.stored);
            }
            assert_eq!(
                runtime
                    .get_code_snippet_selected(selector)
                    .unwrap_err()
                    .code(),
                "cgrx.symbol_ref_not_found"
            );
        }
    }

    fn syntax(node_id: u64, name: &str, path: &str, start: usize, end: usize) -> StoredDocument {
        StoredDocumentWire {
            php_function_target: None,
            php_type_target: None,
            rust_module_target: None,
            rust_self_target: None,
            rust_parameter_target: None,
            ts_lexical_target: None,
            ts_constructor_target: None,
            go_field_target: None,
            go_local_constructor_target: None,
            java_constructor_target: None,
            go_import_path: None,
            go_import_explicit_alias: false,
            go_package: None,
            go_receiver_target: None,
            semantic_fingerprint: None,
            node_id,
            qualified_name: name.into(),
            path: path.into(),
            text: name.into(),
            search_text: name.into(),
            span_start: start,
            span_end: end,
            body_start: start,
            body_end: end,
            provenance: "SYNTAX".into(),
            semantic_tags: Vec::new().into(),
        }
        .into()
    }

    fn containment_syntax(
        node_id: u64,
        name: &str,
        path: &str,
        name_span: ByteRange,
        body: ByteRange,
    ) -> StoredDocument {
        let mut document = syntax(node_id, name, path, name_span.start, name_span.end);
        document.body_start = body.start;
        document.body_end = body.end;
        document
    }

    #[test]
    fn syntax_containment_proves_real_nested_ancestors_not_the_first_file_symbol() {
        let source =
            b"fn anchor() {}\nfn parent() {\n fn middle() { fn child() {} }\n}\nfn sibling() {}\n";
        let documents = extract_path("src/main.rs", source).unwrap().documents;
        let source_hash = Hash32(*blake3::hash(source).as_bytes());
        let hashes = BTreeMap::from([("src/main.rs".to_owned(), source_hash)]);
        let arcs = super::super::containment::syntax_containment_arcs(&documents, &hashes);
        let symbol = |node_id| {
            documents
                .iter()
                .find(|document| document.provenance == "SYNTAX" && document.node_id == node_id)
                .unwrap()
        };
        assert_eq!(
            arcs.iter()
                .map(|arc| {
                    (
                        symbol(arc.source).qualified_name.as_str(),
                        symbol(arc.target).qualified_name.as_str(),
                    )
                })
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                ("parent", "middle"),
                ("parent", "child"),
                ("middle", "child"),
            ])
        );
        assert_eq!(arcs.len(), 3);
        for arc in &arcs {
            let parent = symbol(arc.source);
            let child = symbol(arc.target);
            assert_ne!(arc.source, arc.target);
            assert_eq!(arc.kind, RelationKind::Contains);
            assert!(parent.body_start <= child.body_start && child.body_end <= parent.body_end);
            assert_ne!(
                (parent.body_start, parent.body_end),
                (child.body_start, child.body_end)
            );
            let evidence = arc.evidence.as_ref().unwrap();
            assert_eq!(evidence.path, "src/main.rs");
            assert_eq!(
                evidence.span,
                ByteRange::new(child.span_start, child.span_end)
            );
            assert_eq!(
                &source[evidence.span.start..evidence.span.end],
                child.qualified_name.as_bytes()
            );
            assert_eq!(evidence.source_hash, source_hash);
            assert_eq!(evidence.resolver, ResolverClass::SyntaxExact);
            assert_eq!(evidence.confidence, ConfidenceClass::Proven);
            assert!(evidence.assumptions.is_empty());
            assert!(evidence.counter_evidence.is_empty());
        }
        let mut reversed = documents.clone();
        reversed.reverse();
        assert_eq!(
            super::super::containment::syntax_containment_arcs(&reversed, &hashes),
            arcs
        );
    }

    #[test]
    fn syntax_containment_allows_declaration_names_before_their_own_body() {
        // Arrow initializers may begin after their declaration's name. The
        // child's name and its whole body still belong inside the parent.
        let documents = vec![
            containment_syntax(
                1,
                "same",
                "main.ts",
                ByteRange::new(0, 1),
                ByteRange::new(5, 100),
            ),
            containment_syntax(
                2,
                "same",
                "main.ts",
                ByteRange::new(10, 11),
                ByteRange::new(20, 60),
            ),
            containment_syntax(
                3,
                "same",
                "main.ts",
                ByteRange::new(25, 26),
                ByteRange::new(30, 40),
            ),
        ];
        let hashes = BTreeMap::from([("main.ts".to_owned(), Hash32([7; 32]))]);
        let arcs = super::super::containment::syntax_containment_arcs(&documents, &hashes);
        assert_eq!(
            arcs.iter()
                .map(|arc| (arc.source, arc.target))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([(1, 2), (1, 3), (2, 3)])
        );
        assert_eq!(arcs.len(), 3);
    }

    #[test]
    fn syntax_containment_rejects_invalid_or_unbound_proofs() {
        let parent = containment_syntax(
            1,
            "parent",
            "main.rs",
            ByteRange::new(1, 2),
            ByteRange::new(0, 100),
        );
        let child = containment_syntax(
            2,
            "child",
            "main.rs",
            ByteRange::new(21, 22),
            ByteRange::new(20, 30),
        );
        for case in [
            "missing_hash",
            "zero_hash",
            "cross_file",
            "empty_body",
            "inverted_body",
            "empty_name",
            "inverted_name",
            "empty_parent_name",
            "inverted_parent_body",
            "parent_name_after_own_body",
            "child_name_after_own_body",
            "name_outside_parent",
            "body_overlaps_parent",
            "equal_body",
            "non_syntax",
            "same_node",
            "duplicate_node_other_path",
            "duplicate_node_malformed",
        ] {
            let mut documents = vec![parent.clone(), child.clone()];
            let mut hashes = BTreeMap::from([("main.rs".to_owned(), Hash32([7; 32]))]);
            match case {
                "missing_hash" => hashes.clear(),
                "zero_hash" => {
                    hashes.insert("main.rs".to_owned(), Hash32([0; 32]));
                }
                "cross_file" => documents[1].path = "other.rs".into(),
                "empty_body" => documents[1].body_end = documents[1].body_start,
                "inverted_body" => documents[1].body_end = documents[1].body_start - 1,
                "empty_name" => documents[1].span_end = documents[1].span_start,
                "inverted_name" => documents[1].span_end = documents[1].span_start - 1,
                "empty_parent_name" => documents[0].span_end = documents[0].span_start,
                "inverted_parent_body" => documents[0].body_start = documents[0].body_end + 1,
                "parent_name_after_own_body" => {
                    documents[0].span_start = 110;
                    documents[0].span_end = 111;
                }
                "child_name_after_own_body" => {
                    documents[1].span_start = 31;
                    documents[1].span_end = 32;
                }
                "name_outside_parent" => {
                    documents[1].span_start = 110;
                    documents[1].span_end = 111;
                }
                "body_overlaps_parent" => documents[0].body_end = 25,
                "equal_body" => {
                    documents[1].body_start = documents[0].body_start;
                    documents[1].body_end = documents[0].body_end;
                }
                "non_syntax" => documents[1].provenance = "CALLS".into(),
                "same_node" => documents[1].node_id = documents[0].node_id,
                "duplicate_node_other_path" => {
                    let mut duplicate = child.clone();
                    duplicate.path = "other.rs".into();
                    documents.push(duplicate);
                }
                "duplicate_node_malformed" => {
                    let mut duplicate = child.clone();
                    duplicate.span_end = duplicate.span_start;
                    documents.push(duplicate);
                }
                _ => unreachable!(),
            }
            assert!(
                super::super::containment::syntax_containment_arcs(&documents, &hashes).is_empty(),
                "{case}"
            );
        }
    }

    #[test]
    fn syntax_containment_equal_extent_peers_have_no_unambiguous_parent_role() {
        let documents = vec![
            containment_syntax(
                1,
                "outer",
                "main.rs",
                ByteRange::new(1, 2),
                ByteRange::new(0, 100),
            ),
            containment_syntax(
                2,
                "peer",
                "main.rs",
                ByteRange::new(12, 13),
                ByteRange::new(10, 80),
            ),
            containment_syntax(
                3,
                "peer",
                "main.rs",
                ByteRange::new(15, 16),
                ByteRange::new(10, 80),
            ),
            containment_syntax(
                4,
                "child",
                "main.rs",
                ByteRange::new(21, 22),
                ByteRange::new(20, 30),
            ),
        ];
        let hashes = BTreeMap::from([("main.rs".to_owned(), Hash32([7; 32]))]);
        let arcs = super::super::containment::syntax_containment_arcs(&documents, &hashes);
        assert_eq!(
            arcs.iter()
                .map(|arc| (arc.source, arc.target))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([(1, 2), (1, 3), (1, 4)])
        );
        assert_eq!(arcs.len(), 3);
    }

    #[test]
    fn syntax_containment_includes_proper_subranges_with_shared_boundaries() {
        let documents = vec![
            containment_syntax(
                1,
                "outer",
                "main.rs",
                ByteRange::new(1, 2),
                ByteRange::new(0, 100),
            ),
            containment_syntax(
                2,
                "left",
                "main.rs",
                ByteRange::new(10, 11),
                ByteRange::new(0, 50),
            ),
            containment_syntax(
                3,
                "right",
                "main.rs",
                ByteRange::new(60, 61),
                ByteRange::new(50, 100),
            ),
        ];
        let hashes = BTreeMap::from([("main.rs".to_owned(), Hash32([7; 32]))]);
        let arcs = super::super::containment::syntax_containment_arcs(&documents, &hashes);
        assert_eq!(
            arcs.iter()
                .map(|arc| (arc.source, arc.target))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([(1, 2), (1, 3)])
        );
        assert_eq!(arcs.len(), 2);
    }

    #[test]
    fn syntax_containment_crossing_endpoints_abstain_but_valid_ancestors_survive() {
        let documents = vec![
            containment_syntax(
                1,
                "outer",
                "bad.rs",
                ByteRange::new(1, 2),
                ByteRange::new(0, 100),
            ),
            containment_syntax(
                2,
                "left",
                "bad.rs",
                ByteRange::new(11, 12),
                ByteRange::new(10, 50),
            ),
            containment_syntax(
                3,
                "right",
                "bad.rs",
                ByteRange::new(41, 42),
                ByteRange::new(40, 80),
            ),
            containment_syntax(
                4,
                "nested",
                "bad.rs",
                ByteRange::new(21, 22),
                ByteRange::new(20, 30),
            ),
            containment_syntax(
                5,
                "branch",
                "bad.rs",
                ByteRange::new(91, 92),
                ByteRange::new(90, 95),
            ),
            containment_syntax(
                6,
                "parent",
                "good.rs",
                ByteRange::new(1, 2),
                ByteRange::new(0, 100),
            ),
            containment_syntax(
                7,
                "child",
                "good.rs",
                ByteRange::new(21, 22),
                ByteRange::new(20, 30),
            ),
        ];
        let hashes = BTreeMap::from([
            ("bad.rs".to_owned(), Hash32([7; 32])),
            ("good.rs".to_owned(), Hash32([9; 32])),
        ]);
        let arcs = super::super::containment::syntax_containment_arcs(&documents, &hashes);
        assert_eq!(
            arcs.iter()
                .map(|arc| (arc.source, arc.target))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([(1, 4), (1, 5), (6, 7)])
        );
        assert_eq!(arcs.len(), 3);
    }

    #[test]
    fn syntax_containment_crossings_with_already_rejected_extents_also_abstain() {
        let documents = vec![
            containment_syntax(
                1,
                "left",
                "main.rs",
                ByteRange::new(1, 2),
                ByteRange::new(0, 10),
            ),
            containment_syntax(
                2,
                "right",
                "main.rs",
                ByteRange::new(6, 7),
                ByteRange::new(5, 15),
            ),
            containment_syntax(
                3,
                "inner",
                "main.rs",
                ByteRange::new(8, 9),
                ByteRange::new(7, 11),
            ),
        ];
        let hashes = BTreeMap::from([("main.rs".to_owned(), Hash32([7; 32]))]);
        assert!(super::super::containment::syntax_containment_arcs(&documents, &hashes).is_empty());
    }

    fn call(node_id: u64, name: &str, path: &str, start: usize, end: usize) -> StoredDocument {
        StoredDocumentWire {
            php_function_target: None,
            php_type_target: None,
            rust_module_target: None,
            rust_self_target: None,
            rust_parameter_target: None,
            ts_lexical_target: None,
            ts_constructor_target: None,
            go_field_target: None,
            go_local_constructor_target: None,
            java_constructor_target: None,
            go_import_path: None,
            go_import_explicit_alias: false,
            go_package: None,
            go_receiver_target: None,
            semantic_fingerprint: None,
            node_id,
            qualified_name: name.into(),
            path: path.into(),
            text: name.into(),
            search_text: name.into(),
            span_start: start,
            span_end: end,
            body_start: start,
            body_end: end,
            provenance: "CALLS".into(),
            semantic_tags: vec!["EXACT_CALL".to_owned()].into(),
        }
        .into()
    }

    #[test]
    fn go_field_exact_proof_never_falls_back_with_missing_or_stale_identity() {
        let source = b"package queue\ntype TaskQueue struct { items PriorityQueue }\ntype PriorityQueue []int\nfunc (p PriorityQueue) Len() int { return 0 }\nfunc (q *TaskQueue) Peek() int { return q.items.Len() }";
        let documents = extract_path("queue.go", source).unwrap().documents;
        let hashes = BTreeMap::from([(
            "queue.go".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        assert_eq!(rebuild_arcs(&documents, &hashes, &BTreeMap::new()).len(), 1);
        let proof = documents
            .iter()
            .find_map(|d| d.go_field_target.clone())
            .unwrap();
        for removed in [
            &proof.caller,
            &proof.receiver_type,
            &proof.field_type,
            &proof.target,
        ] {
            let filtered: Vec<_> = documents
                .iter()
                .filter(|d| {
                    !(d.provenance == "SYNTAX"
                        && d.span_start == removed.start
                        && d.span_end == removed.end)
                })
                .cloned()
                .collect();
            assert!(rebuild_arcs(&filtered, &hashes, &BTreeMap::new()).is_empty());
        }
        for variant in 0..4 {
            let mut changed = documents.clone();
            let call = changed
                .iter_mut()
                .find(|d| d.go_field_target.is_some())
                .unwrap();
            match variant {
                0 => call.go_field_target = None,
                1 => call.go_field_target.as_mut().unwrap().package = "wrong".to_owned(),
                2 => call.go_field_target.as_mut().unwrap().field.end = source.len() + 1,
                _ => call.go_field_target.as_mut().unwrap().caller.start += 1,
            }
            assert!(rebuild_arcs(&changed, &hashes, &BTreeMap::new()).is_empty());
        }
        let mut duplicate = documents.clone();
        duplicate.push(
            documents
                .iter()
                .find(|d| d.provenance == "SYNTAX" && d.span_start == proof.target.start)
                .unwrap()
                .clone(),
        );
        assert!(rebuild_arcs(&duplicate, &hashes, &BTreeMap::new()).is_empty());
    }

    // Frozen pre-cache predicate: keeps the differential control independent
    // of the optimized live-set and membership plumbing.
    fn uncached_definitive_arcs<'a>(stored: &'a StoredIndex, scope: &Scope) -> Vec<&'a StoredArc> {
        let live: BTreeSet<_> = stored
            .documents
            .iter()
            .filter(|document| {
                document.provenance == "SYNTAX" && path_in_scope(&document.path, scope)
            })
            .map(|document| document.node_id)
            .collect();
        stored
            .arcs
            .iter()
            .filter(|arc| {
                scope.relation_kinds.contains(&arc.kind)
                    && live.contains(&arc.source)
                    && live.contains(&arc.target)
                    && arc.evidence.as_ref().is_some_and(|evidence| {
                        evidence.is_definitive()
                            && path_in_scope(&evidence.path, scope)
                            && stored.path_hashes.get(&evidence.path) == Some(&evidence.source_hash)
                    })
            })
            .collect()
    }

    #[test]
    fn query_scope_cache_preserves_document_paths_when_node_ids_collide() {
        let (_repo, _state, mut runtime, mut proof) = refresh_fixture("scope-id-collision");
        runtime.stored.documents = vec![
            syntax(1, "scope_node_root", "a.rs", 0, 10),
            syntax(2, "scope_node_target", "m.rs", 0, 10),
            syntax(1, "scope_node_root", "z.rs", 0, 10),
            syntax(2, "scope_node_target", "zz.rs", 0, 10),
        ];
        proof.source = 1;
        proof.target = 2;
        proof.kind = RelationKind::Calls;
        proof.evidence.as_mut().unwrap().path = "a.rs".into();
        proof.evidence.as_mut().unwrap().source_hash = Hash32([7; 32]);
        runtime
            .stored
            .path_hashes
            .insert("a.rs".into(), Hash32([7; 32]));
        runtime.stored.arcs = vec![proof];
        runtime.stored.coverage = CoverageMetadata::default();
        // Load/refresh normalization deduplicates adjacent IDs after sorting
        // by path, not globally: nonadjacent collisions really do survive.
        normalize_stored(&mut runtime.stored);
        assert_eq!(runtime.stored.documents.len(), 4);
        assert!(syntax_document(&runtime.stored, 1).is_none());
        assert!(syntax_document(&runtime.stored, 2).is_none());
        let scope = Scope {
            exclude: vec!["z*.rs".into()],
            ..proof_scope()
        };
        assert_eq!(
            definitive_stored_arcs(&runtime.stored, &scope),
            uncached_definitive_arcs(&runtime.stored, &scope),
        );
        let baseline_paths: Vec<_> = runtime
            .stored
            .documents
            .iter()
            .filter(|d| d.provenance == "SYNTAX" && path_in_scope(&d.path, &scope))
            .map(|d| d.path.as_str())
            .collect();
        assert_eq!(baseline_paths, ["a.rs", "m.rs"]);
        let searched = runtime.search_graph("scope_node", &scope, 10).unwrap();
        let paths: Vec<_> = searched["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, baseline_paths);
        assert_eq!(searched["matches"][0]["callees"], 1);
        assert_eq!(searched["matches"][1]["callers"], 1);
        for root in ["scope_node_root", "SCOPE_NODE_ROOT"] {
            let trace = runtime
                .trace_path(root, None, "callees", 1, &scope, 10)
                .unwrap();
            assert_eq!(trace["root"]["path"], "a.rs");
            assert_eq!(trace["nodes"].as_array().unwrap().len(), 1);
            assert_eq!(trace["nodes"][0]["path"], "m.rs");
        }
        let callers = runtime
            .trace_path("scope_node_target", None, "callers", 1, &scope, 10)
            .unwrap();
        assert_eq!(callers["root"]["path"], "m.rs");
        assert_eq!(callers["nodes"][0]["path"], "a.rs");
    }

    #[test]
    fn query_scope_cache_preserves_proof_filters_and_distinct_degrees() {
        let (_repo, _state, mut runtime, mut proof) = refresh_fixture("scope-proof-matrix");
        proof.kind = RelationKind::Calls;
        let base_documents = runtime.stored.documents.clone();
        // The evidence file has no document: endpoint membership cannot substitute
        // for checking the evidence path or its hash.
        proof.evidence.as_mut().unwrap().path = "proof.rs".into();
        proof.evidence.as_mut().unwrap().source_hash = Hash32([7; 32]);
        runtime
            .stored
            .path_hashes
            .insert("proof.rs".into(), Hash32([7; 32]));
        for case in [
            "valid",
            "candidate",
            "bounded",
            "unresolved",
            "missing-proof",
            "stale-hash",
            "missing-hash",
            "missing-source",
            "missing-target",
            "non-syntax-source",
            "non-syntax-target",
            "excluded-source",
            "excluded-target",
            "excluded-evidence",
            "different-relation",
        ] {
            runtime.stored.documents = base_documents.clone();
            let mut arc = proof.clone();
            let mut scope = proof_scope();
            let expected = usize::from(case == "valid");
            match case {
                "valid" => {}
                "candidate" => {
                    arc.evidence.as_mut().unwrap().confidence = ConfidenceClass::Candidate
                }
                "bounded" => {
                    arc.evidence.as_mut().unwrap().confidence = ConfidenceClass::BoundedSet
                }
                "unresolved" => {
                    arc.evidence.as_mut().unwrap().confidence = ConfidenceClass::Unresolved
                }
                "missing-proof" => arc.evidence = None,
                "stale-hash" => arc.evidence.as_mut().unwrap().source_hash = Hash32([8; 32]),
                "missing-hash" => arc.evidence.as_mut().unwrap().path = "missing.rs".into(),
                "missing-source" => arc.source = u64::MAX,
                "missing-target" => arc.target = u64::MAX,
                "non-syntax-source" | "non-syntax-target" => {
                    let id = if case == "non-syntax-source" {
                        arc.source
                    } else {
                        arc.target
                    };
                    runtime
                        .stored
                        .documents
                        .iter_mut()
                        .find(|d| d.node_id == id)
                        .unwrap()
                        .provenance = "CALLS".into();
                }
                "excluded-source" | "excluded-target" => {
                    let id = if case == "excluded-source" {
                        arc.source
                    } else {
                        arc.target
                    };
                    runtime
                        .stored
                        .documents
                        .iter_mut()
                        .find(|d| d.node_id == id)
                        .unwrap()
                        .path = "outside.rs".into();
                    scope.exclude.push("outside.rs".into());
                }
                "excluded-evidence" => scope.exclude.push("proof.rs".into()),
                "different-relation" => arc.kind = RelationKind::Implements,
                _ => unreachable!(),
            }
            let mut repeated = arc.clone();
            if let Some(evidence) = repeated.evidence.as_mut() {
                evidence.span = ByteRange::new(30, 40);
            }
            runtime.stored.arcs = vec![arc, repeated];
            for indexed in [false, true] {
                runtime.stored.query_index = Default::default();
                if indexed {
                    rebuild_query_index(&mut runtime.stored);
                }
                let baseline = uncached_definitive_arcs(&runtime.stored, &scope);
                assert_eq!(baseline.len(), expected * 2, "{case}, indexed={indexed}");
                assert_eq!(
                    definitive_stored_arcs(&runtime.stored, &scope),
                    baseline,
                    "{case}, indexed={indexed}"
                );
                for name in ["implementation", "contract"] {
                    let found = runtime.search_graph(name, &scope, 10).unwrap();
                    for row in found["matches"].as_array().unwrap() {
                        assert_eq!(
                            row["callers"].as_u64().unwrap() + row["callees"].as_u64().unwrap(),
                            expected as u64,
                            "{case}, indexed={indexed}"
                        );
                    }
                }
            }
        }
        // Relation identity remains part of degree deduplication; duplicate
        // proofs collapse, while CALLS and IMPLEMENTS remain distinct.
        runtime.stored.documents = base_documents;
        let mut implements = proof.clone();
        implements.kind = RelationKind::Implements;
        runtime.stored.arcs = vec![proof.clone(), proof, implements];
        rebuild_query_index(&mut runtime.stored);
        let mut scope = proof_scope();
        scope.relation_kinds.push(RelationKind::Implements);
        assert_eq!(definitive_stored_arcs(&runtime.stored, &scope).len(), 3);
        assert_eq!(
            runtime.search_graph("implementation", &scope, 10).unwrap()["matches"][0]["callees"],
            2
        );
        assert_eq!(
            runtime.search_graph("contract", &scope, 10).unwrap()["matches"][0]["callers"],
            2
        );
        let usages = runtime
            .find_usages("contract", None, &scope, 1, 10)
            .expect("find proven usages across relations");
        assert_eq!(usages["total"], 2);
        assert_eq!(usages["usages"][0]["relation"], "CALLS");
        assert_eq!(usages["usages"][1]["relation"], "IMPLEMENTS");
    }

    #[test]
    fn query_scope_cache_evaluates_each_consulted_path_once() {
        let (_repo, _state, mut runtime, proof) = refresh_fixture("scope-count");
        for node_id in 100..200 {
            runtime
                .stored
                .documents
                .push(syntax(node_id, "repeated", "excluded.rs", 0, 10));
        }
        // Evidence-only paths must share the cache too, including negative results.
        for path in ["proof.rs", "rejected-proof.rs"] {
            runtime
                .stored
                .path_hashes
                .insert(path.into(), Hash32([7; 32]));
            for _ in 0..100 {
                let mut arc = proof.clone();
                let evidence = arc.evidence.as_mut().unwrap();
                evidence.path = path.into();
                evidence.source_hash = Hash32([7; 32]);
                runtime.stored.arcs.push(arc);
            }
        }
        runtime.stored.coverage.excluded_paths = vec![
            "impl.rs".into(),
            "excluded.rs".into(),
            "coverage-only.rs".into(),
        ];
        runtime.stored.coverage.stale_paths = vec!["coverage-only.rs".into(), "proof.rs".into()];
        runtime.stored.coverage.dynamic_dispatch =
            vec!["impl.rs:1-2".into(), "coverage-only.rs:3-4".into()];
        runtime.stored.coverage.parser_error_ranges = vec![
            SourceRange {
                path: "impl.rs".into(),
                start: 1,
                end: 2,
            },
            SourceRange {
                path: "excluded.rs".into(),
                start: 3,
                end: 4,
            },
        ];
        runtime.stored.coverage.traversal_truncated = true;
        rebuild_query_index(&mut runtime.stored);
        let scope = Scope {
            include: vec!["**/*.rs".into()],
            exclude: vec!["excluded.rs".into(), "rejected-*.rs".into()],
            relation_kinds: vec![RelationKind::Calls, RelationKind::Implements],
            max_depth: 1,
        };
        let mut evaluations = BTreeMap::<String, usize>::new();
        let result = runtime
            .search_graph_with_matcher("implementation", &scope, 50, None, false, |path, scope| {
                *evaluations.entry(path.to_owned()).or_default() += 1;
                path_in_scope(path, scope)
            })
            .unwrap();
        assert_eq!(result["total"], 1);
        let expected = BTreeMap::from([
            ("calls.rs".to_owned(), 1),
            ("impl.rs".to_owned(), 1),
            ("excluded.rs".to_owned(), 1),
            ("proof.rs".to_owned(), 1),
            ("rejected-proof.rs".to_owned(), 1),
            ("coverage-only.rs".to_owned(), 1),
        ]);
        assert_eq!(result["coverage_gap_count"], 8);
        println!("path evaluations: {evaluations:?}");
        assert_eq!(evaluations, expected);
    }

    #[test]
    fn search_page_degrees_preserve_full_graph_counts_and_skip_unrelated_proofs() {
        let (_repo, _state, mut runtime, mut proof) = refresh_fixture("search-page-degrees");
        runtime.stored.documents = vec![
            syntax(1, "page_a", "a.rs", 0, 10),
            syntax(2, "page_b", "b.rs", 0, 10),
            syntax(3, "page_c", "c.rs", 0, 10),
            syntax(4, "page_d", "excluded.rs", 0, 10),
        ];
        runtime.stored.coverage = CoverageMetadata::default();
        proof.source = 1;
        proof.target = 2;
        proof.kind = RelationKind::Calls;
        proof.evidence.as_mut().unwrap().path = "proof.rs".into();
        proof.evidence.as_mut().unwrap().source_hash = Hash32([7; 32]);
        runtime
            .stored
            .path_hashes
            .insert("proof.rs".into(), Hash32([7; 32]));
        runtime
            .stored
            .path_hashes
            .insert("unrelated-proof.rs".into(), Hash32([7; 32]));
        runtime
            .stored
            .path_hashes
            .insert("excluded-proof.rs".into(), Hash32([7; 32]));
        let mut repeated = proof.clone();
        repeated.evidence.as_mut().unwrap().span = ByteRange::new(30, 40);
        let mut implements = proof.clone();
        implements.kind = RelationKind::Implements;
        let mut reverse = proof.clone();
        reverse.source = 2;
        reverse.target = 1;
        let mut third = proof.clone();
        third.source = 2;
        third.target = 3;
        let mut self_loop = proof.clone();
        self_loop.source = 3;
        self_loop.target = 3;
        self_loop.evidence.as_mut().unwrap().path = "unrelated-proof.rs".into();
        let mut excluded_endpoint = proof.clone();
        excluded_endpoint.target = 4;
        let mut excluded_proof = reverse.clone();
        excluded_proof.source = 3;
        excluded_proof.evidence.as_mut().unwrap().path = "excluded-proof.rs".into();
        let mut stale = excluded_proof.clone();
        stale.evidence.as_mut().unwrap().path = "proof.rs".into();
        stale.evidence.as_mut().unwrap().source_hash = Hash32([8; 32]);
        let mut missing = excluded_proof.clone();
        missing.evidence = None;
        let mut unselected_kind = excluded_proof.clone();
        unselected_kind.kind = RelationKind::References;
        runtime.stored.arcs = vec![
            proof,
            repeated,
            implements,
            reverse,
            third,
            self_loop,
            excluded_endpoint,
            excluded_proof,
            stale,
            missing,
            unselected_kind,
        ];
        let scope = Scope {
            include: vec!["**".into()],
            exclude: vec!["excluded.rs".into(), "excluded-proof.rs".into()],
            relation_kinds: vec![RelationKind::Calls, RelationKind::Implements],
            max_depth: 1,
        };
        let mut indexed_pages = Vec::new();
        for indexed in [true, false] {
            runtime.stored.query_index = Default::default();
            if indexed {
                rebuild_query_index(&mut runtime.stored);
            }
            let full = runtime.search_graph("page_", &scope, 50).unwrap();
            assert_eq!(full["total"], 3);
            for (offset, (callers, callees)) in [(1, 2), (2, 2), (2, 1)].into_iter().enumerate() {
                let page = runtime
                    .search_graph_page("page_", &scope, 1, offset, None, false)
                    .unwrap();
                assert_eq!(page["matches"][0], full["matches"][offset]);
                assert_eq!(page["matches"][0]["callers"], callers);
                assert_eq!(page["matches"][0]["callees"], callees);
                if indexed {
                    indexed_pages.push(page);
                } else {
                    assert_eq!(page, indexed_pages[offset]);
                }
            }
        }
        rebuild_query_index(&mut runtime.stored);
        for (query, offset, has_results) in [
            ("page_", 0, true),
            ("absent requested", 0, false),
            ("page_", 3, false),
        ] {
            let mut evaluations = BTreeMap::<String, usize>::new();
            let found = runtime
                .search_graph_page_with_matcher(
                    query,
                    &scope,
                    (1, offset),
                    None,
                    false,
                    |path, scope| {
                        *evaluations.entry(path.into()).or_default() += 1;
                        path_in_scope(path, scope)
                    },
                )
                .unwrap();
            assert_eq!(
                !found["matches"].as_array().unwrap().is_empty(),
                has_results
            );
            assert!(
                !evaluations.contains_key("unrelated-proof.rs"),
                "{query}: {evaluations:?}"
            );
            assert_eq!(evaluations.contains_key("proof.rs"), has_results);
            assert!(evaluations.values().all(|count| *count == 1));
        }
    }

    #[test]
    fn bounded_fuzzy_search_preserves_lane_priority_distance_order_and_pages() {
        let (_repo, _state, mut runtime, _) = refresh_fixture("bounded-fuzzy-ranking");
        runtime.stored.documents = vec![
            syntax(1, "http_request", "z.rs", 0, 10),
            syntax(2, "http_request_extra", "y.rs", 0, 10),
            syntax(3, "pre_http_request", "x.rs", 0, 10),
            syntax(4, "HTTPRequest", "w.rs", 0, 10),
            syntax(5, "literalcarrier", "v.rs", 0, 10),
            syntax(6, "tokenstorage", "u.rs", 0, 10),
            syntax(7, "http_requesx", "z.rs", 20, 30),
            syntax(8, "http_requext", "a.rs", 0, 10),
            syntax(9, "htxp_requesx", "a.rs", 20, 30),
            syntax(10, "hxxp_requesx", "0.rs", 0, 10),
            syntax(11, "xxxx_requesx", "0.rs", 20, 30),
        ];
        runtime.stored.documents[4].search_text = "http_request".into();
        runtime.stored.documents[5].search_text = "HTTPRequest".into();
        runtime.stored.arcs.clear();
        runtime.stored.coverage = CoverageMetadata::default();
        rebuild_query_index(&mut runtime.stored);
        let found = runtime
            .search_graph_filtered("http_request", &proof_scope(), 50, None, true)
            .unwrap();
        let identities: Vec<_> = found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["node_id"].as_u64().unwrap(),
                    row["matched_by"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            identities,
            [
                (1, "symbol"),
                (2, "symbol"),
                (3, "symbol"),
                (4, "symbol_tokens"),
                (5, "body"),
                (6, "body_tokens"),
                (8, "fuzzy"),
                (7, "fuzzy"),
                (9, "fuzzy"),
                (10, "fuzzy"),
            ]
        );
        let page = runtime
            .search_graph_page("http_request", &proof_scope(), 2, 6, None, true)
            .unwrap();
        assert_eq!(
            page["matches"].as_array().unwrap(),
            &found["matches"].as_array().unwrap()[6..8]
        );
        assert_eq!(page["total"], 10);
        assert_eq!(page["page"]["next_offset"], 8);
        let names_only = runtime
            .search_graph("http_request", &proof_scope(), 50)
            .unwrap();
        let names_only_ids: Vec<_> = names_only["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["node_id"].as_u64().unwrap())
            .collect();
        assert_eq!(names_only_ids, [1, 2, 3, 4, 8, 7, 9, 10]);
    }

    #[test]
    fn bounded_fuzzy_search_preserves_thresholds_and_query_eligibility() {
        let (_repo, _state, mut runtime, _) = refresh_fixture("bounded-fuzzy-eligibility");
        runtime.stored.arcs.clear();
        runtime.stored.coverage = CoverageMetadata::default();
        for (query, name, expected) in [
            ("abcd", "abcx", true),
            ("abcd", "abxx", false),
            ("abcd", "abdc", false),
            ("abcdefgh", "xbcdefgx", true),
            ("abcdefgh", "xxcdefgx", false),
            ("abcdefghi", "xxxdefghi", true),
            ("abcdefghi", "xxxxefghi", false),
            ("ab_cd", "ab_ce", true),
            ("ab cd", "abxd", false),
            ("ab\tcd", "abxd", false),
            ("ab\u{a0}cd", "abxd", false),
            ("_", "a", false),
            (" abcd ", "abcx", true),
            ("parser", "paresr", true),
        ] {
            runtime.stored.documents = vec![syntax(1, name, "main.rs", 0, name.len())];
            rebuild_query_index(&mut runtime.stored);
            let found = runtime.search_graph(query, &proof_scope(), 50).unwrap();
            assert_eq!(
                found["total"],
                usize::from(expected),
                "query={query:?}, name={name:?}"
            );
            if expected {
                assert_eq!(found["matches"][0]["matched_by"], "fuzzy");
            }
        }
    }

    #[test]
    fn bounded_fuzzy_search_uses_folded_unicode_scalar_distances() {
        let (_repo, _state, mut runtime, _) = refresh_fixture("bounded-fuzzy-unicode");
        runtime.stored.arcs.clear();
        runtime.stored.coverage = CoverageMetadata::default();
        for (query, name, expected) in [
            ("ёжик", "ёжих", true),
            ("ёжик", "яжих", false),
            ("éabc", "Жabc", true),
            ("İabc", "İaxz", true),
            ("İabc", "iaxz", false),
            ("İabc", "iabc", true),
            ("istanbul", "İstanbul", true),
            ("iabc", "İabx", false),
            ("café", "cafe\u{301}", false),
        ] {
            runtime.stored.documents = vec![syntax(1, name, "main.rs", 0, name.len())];
            rebuild_query_index(&mut runtime.stored);
            let found = runtime.search_graph(query, &proof_scope(), 50).unwrap();
            assert_eq!(
                found["total"],
                usize::from(expected),
                "query={query:?}, name={name:?}"
            );
            if expected {
                assert_eq!(found["matches"][0]["matched_by"], "fuzzy");
            }
        }
    }

    #[test]
    fn bounded_fuzzy_search_keeps_long_hits_and_rejects_long_misses() {
        let (_repo, _state, mut runtime, _) = refresh_fixture("bounded-fuzzy-long");
        let query = "a".repeat(16_000);
        runtime.stored.documents = (1..=4)
            .map(|distance| {
                let name = format!("{}{}", "a".repeat(16_000 - distance), "b".repeat(distance));
                syntax(distance as u64, &name, "long.rs", 4 - distance, 16_000)
            })
            .chain(std::iter::once(syntax(
                5,
                &"c".repeat(16_000),
                "long.rs",
                5,
                16_000,
            )))
            .collect();
        runtime.stored.arcs.clear();
        runtime.stored.coverage = CoverageMetadata::default();
        rebuild_query_index(&mut runtime.stored);
        let found = runtime.search_graph(&query, &proof_scope(), 50).unwrap();
        let identities: Vec<_> = found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["node_id"].as_u64().unwrap(),
                    row["matched_by"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(identities, [(1, "fuzzy"), (2, "fuzzy"), (3, "fuzzy")]);
        for length in [16_000, 15_996] {
            assert_eq!(
                runtime
                    .search_graph(&"b".repeat(length), &proof_scope(), 50)
                    .unwrap()["total"],
                0
            );
        }
    }

    #[test]
    fn rebuilt_arc_carries_exact_call_site_evidence() {
        let documents = vec![
            syntax(1, "caller", "src/main.py", 0, 80),
            syntax(2, "target", "src/main.py", 90, 110),
            call(3, "target", "src/main.py", 20, 28),
        ];
        let hash = Hash32([4; 32]);
        let arcs = rebuild_arcs(
            &documents,
            &BTreeMap::from([("src/main.py".to_owned(), hash)]),
            &BTreeMap::new(),
        );
        assert_eq!(
            arcs,
            vec![StoredArc {
                source: 1,
                target: 2,
                kind: RelationKind::Calls,
                evidence: Some(EdgeEvidence {
                    path: "src/main.py".to_owned(),
                    span: ByteRange::new(20, 28),
                    source_hash: hash,
                    resolver: ResolverClass::SyntaxExact,
                    confidence: ConfidenceClass::Proven,
                    assumptions: Vec::new(),
                    counter_evidence: Vec::new(),
                }),
            }]
        );
    }

    #[test]
    fn legacy_arc_without_evidence_is_rebuilt_from_documents() {
        let mut stored = StoredIndex {
            extraction_revision: EXTRACTION_REVISION,
            cargo_manifests: BTreeMap::new(),
            rust_files: BTreeMap::new(),
            python_files: BTreeMap::new(),
            ts_files: BTreeMap::new(),
            ts_resolution_configs: BTreeMap::new(),
            go_modules: BTreeMap::new(),
            snapshot: RepoSnapshot {
                repo_revision: "test".to_owned(),
                working_tree_digest: Hash32([0; 32]),
                graph_generation: 7,
            },
            index_input_bytes: 0,
            indexed_files: 1,
            scip_edges: 0,
            scip_resolution_revision: None,
            scip_input_hash: None,
            path_hashes: BTreeMap::from([("src/main.py".to_owned(), Hash32([4; 32]))]),
            documents: vec![
                syntax(1, "caller", "src/main.py", 0, 80),
                syntax(2, "target", "src/main.py", 90, 110),
                call(3, "target", "src/main.py", 20, 28),
            ],
            arcs: vec![StoredArc {
                source: 1,
                target: 2,
                kind: RelationKind::Calls,
                evidence: None,
            }],
            query_index: Default::default(),
            similarity_index: Default::default(),
            coverage: CoverageMetadata::default(),
        };
        normalize_stored(&mut stored);
        assert_eq!(stored.arcs.len(), 1);
        assert!(stored.arcs.iter().all(|arc| arc.evidence.is_some()));
    }

    #[test]
    fn proof_bearing_non_calls_arc_survives_open_normalization_unchanged() {
        let preserved = StoredArc {
            source: 1,
            target: 2,
            kind: RelationKind::Implements,
            evidence: Some(EdgeEvidence {
                path: "src/trait.rs".to_owned(),
                span: ByteRange::new(5, 11),
                source_hash: Hash32([7; 32]),
                resolver: ResolverClass::CompilerConfirmed,
                confidence: ConfidenceClass::Proven,
                assumptions: vec![Hash32([8; 32])],
                counter_evidence: vec![Hash32([9; 32])],
            }),
        };
        let mut stored = StoredIndex {
            extraction_revision: EXTRACTION_REVISION,
            cargo_manifests: BTreeMap::new(),
            rust_files: BTreeMap::new(),
            python_files: BTreeMap::new(),
            ts_files: BTreeMap::new(),
            ts_resolution_configs: BTreeMap::new(),
            go_modules: BTreeMap::new(),
            snapshot: RepoSnapshot {
                repo_revision: "test".to_owned(),
                working_tree_digest: Hash32([0; 32]),
                graph_generation: 7,
            },
            index_input_bytes: 0,
            indexed_files: 1,
            scip_edges: 0,
            scip_resolution_revision: None,
            scip_input_hash: None,
            path_hashes: BTreeMap::from([("src/trait.rs".to_owned(), Hash32([7; 32]))]),
            documents: vec![
                syntax(1, "implementation", "src/trait.rs", 0, 40),
                syntax(2, "trait", "src/trait.rs", 41, 80),
            ],
            arcs: vec![preserved.clone()],
            query_index: Default::default(),
            similarity_index: Default::default(),
            coverage: CoverageMetadata::default(),
        };

        normalize_stored(&mut stored);

        assert_eq!(stored.arcs, vec![preserved]);
    }

    #[test]
    fn refresh_invalidates_non_calls_even_on_unrelated_source_change() {
        let (repository, _state, mut runtime, preserved) =
            refresh_fixture("preserve-non-calls-refresh");
        fs::write(
            repository.path().join("calls.rs"),
            b"fn target() {}\nfn caller() { target(); target(); }\n",
        )
        .expect("change unrelated call source");

        assert!(runtime.refresh(repository.path()).expect("refresh source"));

        assert!(!runtime.stored.arcs.contains(&preserved));
    }

    #[test]
    fn refresh_drops_changed_or_deleted_non_calls_evidence() {
        let (changed_repository, _changed_state, mut changed_runtime, _) =
            refresh_fixture("changed-non-calls-refresh");
        fs::write(
            changed_repository.path().join("impl.rs"),
            b"fn implementation() { println!(\"changed\"); }\nfn contract() {}\n",
        )
        .expect("change evidence source");
        assert!(
            changed_runtime
                .refresh(changed_repository.path())
                .expect("refresh changed evidence source")
        );
        assert!(
            changed_runtime
                .stored
                .arcs
                .iter()
                .all(|arc| arc.kind != RelationKind::Implements)
        );

        let (deleted_repository, _deleted_state, mut deleted_runtime, _) =
            refresh_fixture("deleted-non-calls-refresh");
        fs::remove_file(deleted_repository.path().join("impl.rs")).expect("delete evidence source");
        assert!(
            deleted_runtime
                .refresh(deleted_repository.path())
                .expect("refresh deleted evidence source")
        );
        assert!(!deleted_runtime.stored.path_hashes.contains_key("impl.rs"));
        assert!(
            deleted_runtime
                .stored
                .arcs
                .iter()
                .all(|arc| arc.kind != RelationKind::Implements)
        );
    }
    #[test]
    fn legacy_rust_rebuild_rejects_shadowed_binding_with_positive_control() {
        for (source, expected) in [
            ("fn target() {} fn caller(target: fn()) { target(); }", 0),
            ("fn target() {} fn caller() { target(); }", 1),
        ] {
            let path = "main.rs";
            let mut extracted = extract_path(path, source.as_bytes()).unwrap();
            let call_start = source.rfind("target();").unwrap();
            if extracted
                .documents
                .iter()
                .all(|document| document.provenance != "CALLS")
            {
                extracted.documents.push(call(
                    999,
                    "target",
                    path,
                    call_start,
                    call_start + "target()".len(),
                ));
            }
            let hash = Hash32(*blake3::hash(source.as_bytes()).as_bytes());
            let mut stored = StoredIndex {
                extraction_revision: EXTRACTION_REVISION,
                cargo_manifests: BTreeMap::new(),
                rust_files: BTreeMap::new(),
                python_files: BTreeMap::new(),
                ts_files: BTreeMap::new(),
                ts_resolution_configs: BTreeMap::new(),
                go_modules: BTreeMap::new(),
                snapshot: RepoSnapshot {
                    repo_revision: "test".into(),
                    working_tree_digest: Hash32([0; 32]),
                    graph_generation: 7,
                },
                index_input_bytes: 0,
                indexed_files: 1,
                scip_edges: 0,
                scip_resolution_revision: None,
                scip_input_hash: None,
                path_hashes: BTreeMap::from([(path.to_owned(), hash)]),
                documents: extracted.documents,
                arcs: vec![StoredArc {
                    source: 999,
                    target: 998,
                    kind: RelationKind::Calls,
                    evidence: None,
                }],
                query_index: Default::default(),
                similarity_index: Default::default(),
                coverage: CoverageMetadata::default(),
            };
            normalize_stored(&mut stored);
            assert_eq!(stored.arcs.len(), expected, "{source}");
        }
    }

    #[test]
    fn rebuild_omits_arc_without_path_hash() {
        let documents = vec![
            syntax(1, "caller", "main.py", 0, 80),
            syntax(2, "target", "main.py", 90, 110),
            call(3, "target", "main.py", 20, 28),
        ];
        assert!(rebuild_arcs(&documents, &BTreeMap::new(), &BTreeMap::new()).is_empty());
    }

    #[test]
    fn legacy_json_is_rebuilt_from_documents_not_old_endpoints() {
        let legacy: StoredArc = serde_json::from_str(r#"{"source":999,"target":998}"#).unwrap();
        assert_eq!(legacy.kind, RelationKind::Calls);
        assert!(legacy.evidence.is_none());
        let hash = Hash32([4; 32]);
        let mut stored = StoredIndex {
            extraction_revision: EXTRACTION_REVISION,
            cargo_manifests: BTreeMap::new(),
            rust_files: BTreeMap::new(),
            python_files: BTreeMap::new(),
            ts_files: BTreeMap::new(),
            ts_resolution_configs: BTreeMap::new(),
            go_modules: BTreeMap::new(),
            snapshot: RepoSnapshot {
                repo_revision: "test".into(),
                working_tree_digest: Hash32([0; 32]),
                graph_generation: 7,
            },
            index_input_bytes: 0,
            indexed_files: 1,
            scip_edges: 0,
            scip_resolution_revision: None,
            scip_input_hash: None,
            path_hashes: BTreeMap::from([("main.py".to_owned(), hash)]),
            documents: vec![
                syntax(1, "caller", "main.py", 0, 80),
                syntax(2, "target", "main.py", 90, 110),
                call(3, "target", "main.py", 20, 28),
            ],
            arcs: vec![legacy],
            query_index: Default::default(),
            similarity_index: Default::default(),
            coverage: CoverageMetadata::default(),
        };
        normalize_stored(&mut stored);
        assert_eq!(
            stored.arcs,
            vec![StoredArc {
                source: 1,
                target: 2,
                kind: RelationKind::Calls,
                evidence: Some(EdgeEvidence {
                    path: "main.py".into(),
                    span: ByteRange::new(20, 28),
                    source_hash: hash,
                    resolver: ResolverClass::SyntaxExact,
                    confidence: ConfidenceClass::Proven,
                    assumptions: vec![],
                    counter_evidence: vec![]
                })
            }]
        );
    }

    fn proof_scope() -> Scope {
        Scope {
            include: vec![],
            exclude: vec![],
            relation_kinds: vec![RelationKind::Calls],
            max_depth: 2,
        }
    }

    #[test]
    fn task_context_maps_common_russian_code_terms() {
        for (term, expected) in [
            ("статистики", "stats"),
            ("хранилище", "storage"),
            ("подключений", "connection"),
            ("секрета", "secret"),
            ("авторизации", "auth"),
            ("аварии", "incident"),
            ("дашборда", "dashboard"),
            ("обновиться", "refresh"),
        ] {
            assert_eq!(super::task_terms::russian_alias(term), Some(expected));
        }
    }

    #[test]
    fn feedback_unresolved_calls_are_only_hints() {
        let (repo, _state, mut runtime, _) = refresh_fixture("fallback-call");
        fs::write(repo.path().join("calls.rs"), "fn caller(callback: fn()) { callback(); }\nfn dispatch() { let cb = implementation; cb(); }\nfn other() { implementation_extra(); }").unwrap();
        runtime.refresh(repo.path()).unwrap();
        let packet = runtime
            .prepare_task_context("implementation", &proof_scope())
            .unwrap();
        assert_eq!(packet["callers"], json!([]));
        assert_eq!(
            packet["reference_hints"][0]["symbol"], "dispatch",
            "{packet}"
        );
        assert_eq!(packet["reference_hints"].as_array().unwrap().len(), 1);
        let usages = runtime
            .find_usages("implementation", None, &proof_scope(), 1, 10)
            .unwrap();
        assert_eq!(usages["total"], 0);
        assert_eq!(
            usages["reference_hints"][0]["symbol"], "dispatch",
            "{usages}"
        );
        assert_eq!(usages["reference_hints"][0]["basis"], "identifier_only");
        let mut scope = proof_scope();
        scope.exclude.push("calls.rs".into());
        let limited = runtime
            .prepare_task_context("implementation", &scope)
            .unwrap();
        assert!(limited["reference_hints"].is_null());
        let scoped = runtime
            .find_usages("implementation", None, &scope, 1, 10)
            .unwrap();
        assert!(scoped["reference_hints"].is_null());
        // Earlier paths in another module must not crowd out local references.
        fs::create_dir(repo.path().join("aaa")).unwrap();
        fs::write(
            repo.path().join("aaa/remote.rs"),
            "fn remote() { let cb = implementation; cb(); }",
        )
        .unwrap();
        runtime.refresh(repo.path()).unwrap();
        let ranked = runtime
            .prepare_task_context("implementation", &proof_scope())
            .unwrap();
        assert_eq!(ranked["reference_hints"][0]["symbol"], "dispatch");
        assert_eq!(ranked["reference_hints"][1]["symbol"], "remote");
        assert!(
            ranked["reference_hints"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["confidence"] == "unverified")
        );
    }

    #[test]
    fn task_context_reuses_terms_only_for_an_unchanged_graph() {
        let (repo, _state, mut runtime, _) = refresh_fixture("task-index");
        let scope = proof_scope();
        runtime.prepare_task_context("caller", &scope).unwrap();
        assert!(runtime.stored.task_terms.get().is_none());
        runtime
            .prepare_task_context("check implementation", &scope)
            .unwrap();
        assert!(runtime.stored.task_terms.get().is_some());
        runtime.refresh(repo.path()).unwrap();
        assert!(runtime.stored.task_terms.get().is_some());
        fs::write(repo.path().join("calls.rs"), "fn replacement() {}").unwrap();
        runtime.refresh(repo.path()).unwrap();
        assert!(runtime.stored.task_terms.get().is_none());
    }

    #[test]
    fn runtime_definitive_consumers_reject_non_proven_and_out_of_relation_arcs() {
        for confidence in [
            ConfidenceClass::Candidate,
            ConfidenceClass::BoundedSet,
            ConfidenceClass::Unresolved,
            ConfidenceClass::Proven,
        ] {
            for kind in [RelationKind::Calls, RelationKind::Implements] {
                let (_repo, _state, mut runtime, mut proof) =
                    refresh_fixture("definitive-consumers");
                proof.kind = kind;
                proof.evidence.as_mut().unwrap().confidence = confidence;
                runtime.stored.arcs = vec![proof.clone()];
                normalize_stored(&mut runtime.stored);
                let scope = proof_scope();
                let expected = confidence == ConfidenceClass::Proven && kind == RelationKind::Calls;
                let search = runtime.search_graph("implementation", &scope, 1).unwrap();
                assert_eq!(
                    search["matches"][0]["callees"],
                    usize::from(expected),
                    "search {confidence:?} {kind:?}"
                );
                let trace = runtime
                    .trace_path("implementation", None, "callees", 1, &scope, 10)
                    .unwrap();
                assert_eq!(
                    trace["nodes"].as_array().unwrap().len(),
                    usize::from(expected),
                    "trace {confidence:?} {kind:?}"
                );
                let report = runtime
                    .orient(QueryRequest {
                        task: "implementation".to_owned(),
                        scope,
                        mode: Mode::Precise,
                        token_budget: 800,
                    })
                    .unwrap();
                assert_eq!(
                    report
                        .compiled
                        .packed
                        .records
                        .iter()
                        .any(|r| r.node_id == proof.target),
                    expected,
                    "orient {confidence:?} {kind:?}"
                );
                assert_eq!(
                    report
                        .compiled
                        .packed
                        .records
                        .iter()
                        .any(|r| r.neighbors.contains(&proof.target)),
                    expected,
                    "neighbors {confidence:?} {kind:?}"
                );
            }
        }
    }

    #[test]
    fn refresh_keeps_non_calls_only_without_source_change() {
        let (repo, _state, mut runtime, preserved) = refresh_fixture("no-change-proof");
        assert!(!runtime.refresh(repo.path()).unwrap());
        assert!(runtime.stored.arcs.contains(&preserved));
    }

    #[test]
    fn refresh_invalidates_non_calls_on_target_only_change_or_deletion() {
        for delete in [false, true] {
            let (repo, _state, mut runtime, mut proof) = refresh_fixture("target-change-proof");
            let target = runtime
                .stored
                .documents
                .iter()
                .find(|d| d.provenance == "SYNTAX" && d.qualified_name == "target")
                .unwrap()
                .node_id;
            proof.target = target;
            runtime.stored.arcs = vec![proof.clone()];
            if delete {
                fs::remove_file(repo.path().join("calls.rs")).unwrap();
            } else {
                fs::write(
                    repo.path().join("calls.rs"),
                    b"fn target() { let required = 1; }\nfn caller() {}\n",
                )
                .unwrap();
            }
            assert!(runtime.refresh(repo.path()).unwrap());
            assert_eq!(
                runtime.stored.path_hashes.get("impl.rs"),
                Some(&proof.evidence.as_ref().unwrap().source_hash)
            );
            if !delete {
                assert!(runtime.stored.documents.iter().any(|d| d.node_id == target));
            }
            assert!(
                !runtime
                    .stored
                    .arcs
                    .iter()
                    .any(|a| a.kind == RelationKind::Implements)
            );
        }
    }

    #[test]
    fn mixed_legacy_migration_preserves_valid_non_calls_proof() {
        let (_repo, _state, mut runtime, proof) = refresh_fixture("mixed-legacy");
        runtime
            .stored
            .arcs
            .push(serde_json::from_str(r#"{"source":999,"target":998}"#).unwrap());
        normalize_stored(&mut runtime.stored);
        assert!(runtime.stored.arcs.contains(&proof));
        assert!(
            runtime
                .stored
                .arcs
                .iter()
                .all(|a| a.evidence.is_some() && a.source != 999)
        );
        assert!(
            runtime
                .stored
                .arcs
                .iter()
                .any(|a| a.kind == RelationKind::Calls)
        );
    }
}

#[cfg(test)]
mod go_replacement_parser_tests {
    use super::go_module_name;

    #[test]
    fn ancestor_replacement_and_ambiguous_blocks_are_not_module_proof() {
        for source in [
            "module example/vpn\nreplace example => ./other\n",
            "module vpn\nreplace (\nexample/lib => ./lib\nreplace other/lib => ./other\n)\n",
            "module vpn\nreplace example/lib nope => ./lib\n",
            "module vpn\nreplace example/lib => ./lib unexpected\n",
        ] {
            assert_eq!(go_module_name(source.as_bytes()), None, "{source}");
        }
    }
}

#[cfg(test)]
mod compact_storage_tests {
    use super::*;

    fn document() -> StoredDocument {
        serde_json::from_value(json!({
            "node_id": 7, "qualified_name": "Target", "path": "src/api.go",
            "text": "Target", "span_start": 11, "span_end": 17,
            "provenance": "SYNTAX"
        }))
        .unwrap()
    }

    #[test]
    fn sparse_details_have_no_allocation_for_plain_document() {
        let plain = document();
        assert!(plain.details.is_none());
        let mut touched = plain.clone();
        touched.go_import_path = None;
        assert_eq!(plain, touched);
        assert_eq!(
            serde_json::to_vec(&plain).unwrap(),
            serde_json::to_vec(&touched).unwrap()
        );
    }

    #[test]
    fn sparse_go_field_proof_uses_one_pointer_per_document() {
        let mut doc = document();
        assert_eq!(
            std::mem::size_of_val(&doc.go_field_target),
            std::mem::size_of::<usize>()
        );
        doc.go_field_target = Some(
            serde_json::from_value(json!({
                "package": "queue", "caller": {"start": 1, "end": 5},
                "receiver_type": {"start": 10, "end": 19}, "field": {"start": 22, "end": 27},
                "field_type": {"start": 30, "end": 43}, "target": {"start": 50, "end": 53}
            }))
            .unwrap(),
        );
        assert_eq!(
            std::mem::size_of_val(&doc.go_field_target),
            std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn sparse_go_field_proof_preserves_json_shape() {
        let mut doc = document();
        assert!(
            serde_json::to_value(&doc)
                .unwrap()
                .get("go_field_target")
                .is_none()
        );
        let proof = json!({
            "package": "queue", "caller": {"start": 1, "end": 5},
            "receiver_type": {"start": 10, "end": 19}, "field": {"start": 22, "end": 27},
            "field_type": {"start": 30, "end": 43}, "target": {"start": 50, "end": 53}
        });
        doc.go_field_target = Some(serde_json::from_value(proof.clone()).unwrap());
        let encoded = serde_json::to_value(&doc).unwrap();
        assert_eq!(encoded["go_field_target"], proof);
        assert_eq!(
            serde_json::from_value::<StoredDocument>(encoded).unwrap(),
            doc
        );
        assert_eq!(
            EXTRACTION_REVISION,
            333 + if cgrx_languages::EXPERIMENTAL_PHP_ENABLED {
                2
            } else {
                0
            } + if cgrx_languages::EXPERIMENTAL_JAVASCRIPT_ENABLED {
                8
            } else {
                0
            }
        );
    }

    #[test]
    fn compact_storage_omits_only_default_metadata() {
        let doc = document();
        let value = serde_json::to_value(&doc).unwrap();
        for field in [
            "go_import_explicit_alias",
            "search_text",
            "body_start",
            "body_end",
            "semantic_tags",
        ] {
            assert!(value.get(field).is_none(), "redundant default: {field}");
        }
        for field in [
            "node_id",
            "qualified_name",
            "path",
            "text",
            "span_start",
            "span_end",
            "provenance",
        ] {
            assert!(
                value.get(field).is_some(),
                "required identity lost: {field}"
            );
        }
        assert_eq!(
            serde_json::from_value::<StoredDocument>(value).unwrap(),
            doc
        );
    }

    #[test]
    fn compact_storage_retains_nondefault_proof_and_search_metadata() {
        let mut doc = document();
        doc.go_import_path = Some("example.test/foo".to_owned());
        doc.go_import_explicit_alias = true;
        doc.go_package = Some("actual".to_owned());
        doc.search_text = "func Target() {}".into();
        doc.body_start = 3;
        doc.body_end = 42;
        doc.semantic_tags = vec!["EXACT_CALL".to_owned()].into();
        let value = serde_json::to_value(&doc).unwrap();
        assert_eq!(value["go_import_explicit_alias"], true);
        assert_eq!(value["go_package"], "actual");
        assert_eq!(value["search_text"], "func Target() {}");
        assert_eq!(value["body_start"], 3);
        assert_eq!(value["body_end"], 42);
        assert_eq!(value["semantic_tags"], json!(["EXACT_CALL"]));
        assert_eq!(
            serde_json::from_value::<StoredDocument>(value).unwrap(),
            doc
        );
    }

    #[test]
    fn compact_storage_accepts_legacy_dense_and_missing_defaults_identically() {
        let doc = document();
        let mut dense = serde_json::to_value(&doc).unwrap();
        for (key, value) in [
            ("go_import_explicit_alias", json!(false)),
            ("search_text", json!("")),
            ("body_start", json!(0)),
            ("body_end", json!(0)),
            ("semantic_tags", json!([])),
        ] {
            dense[key] = value;
        }
        let from_dense: StoredDocument = serde_json::from_value(dense).unwrap();
        assert_eq!(from_dense, doc);
        let encoded = serde_json::to_value(&from_dense).unwrap();
        assert!(encoded.get("go_import_explicit_alias").is_none());
        assert_eq!(
            serde_json::from_value::<StoredDocument>(encoded).unwrap(),
            doc
        );
    }

    #[test]
    fn compact_storage_does_not_coerce_invalid_metadata_to_defaults() {
        for (key, invalid) in [
            ("go_import_explicit_alias", json!("false")),
            ("go_import_explicit_alias", json!(null)),
            ("body_start", json!(-1)),
            ("semantic_tags", json!("")),
            ("search_text", json!(false)),
        ] {
            let mut value = serde_json::to_value(document()).unwrap();
            value[key] = invalid;
            assert!(
                serde_json::from_value::<StoredDocument>(value).is_err(),
                "{key}"
            );
        }
    }
}

#[cfg(test)]
mod ts_inventory_cache_tests {
    use super::ts_helpers::{
        DIRECTORY_READS, INVENTORY_BUILDS, MODULE_EXPANSIONS, SOURCE_READS, TsDirectoryCache,
    };
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn repeated_named_imports_expand_once_per_inventory_pass() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "cgrx-candidate-cache-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&fixture.0).unwrap();
        let source = "import { a, b, c } from './worker'; export { d, e } from './worker';";
        fs::write(fixture.0.join("main.ts"), source).unwrap();
        let hash = Hash32(*blake3::hash(source.as_bytes()).as_bytes());
        let mut files = BTreeMap::from([(
            "main.ts".to_owned(),
            StoredTsFileFacts {
                source_hash: hash,
                facts: TsFileFacts::parse("main.ts", source.as_bytes()),
                inventory_only: false,
            },
        )]);
        let mut hashes = BTreeMap::from([("main.ts".to_owned(), hash)]);
        let mut configs = BTreeMap::new();
        for pass in 0..2 {
            INVENTORY_BUILDS.with(|n| n.set(0));
            MODULE_EXPANSIONS.with(|n| n.set(0));
            let (_, invalid) =
                scan_ts_inventory(&fixture.0, &mut hashes, &mut files, &mut configs).unwrap();
            assert!(invalid.is_empty());
            assert_eq!(
                INVENTORY_BUILDS.with(Cell::get),
                1,
                "one candidate set per pass"
            );
            assert_eq!(
                MODULE_EXPANSIONS.with(Cell::get),
                1,
                "one expansion per distinct module"
            );
            if pass == 0 {
                fs::write(fixture.0.join("worker.ts"), "export function a() {}").unwrap();
            } else {
                assert!(
                    files["worker.ts"].inventory_only,
                    "new filesystem target remains a presence blocker"
                );
            }
        }
    }

    #[test]
    fn directory_reads_are_shared_within_inventory_but_not_across_refreshes() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "cgrx-dir-cache-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(fixture.0.join("src/nested")).unwrap();
        let mut files = BTreeMap::new();
        let mut hashes = BTreeMap::new();
        let mut add = |path: String, source: String| {
            fs::write(fixture.0.join(&path), &source).unwrap();
            let hash = Hash32(*blake3::hash(source.as_bytes()).as_bytes());
            hashes.insert(path.clone(), hash);
            files.insert(
                path.clone(),
                StoredTsFileFacts {
                    source_hash: hash,
                    facts: TsFileFacts::parse(&path, source.as_bytes()),
                    inventory_only: false,
                },
            );
        };
        let mut imports = String::new();
        for i in 0..8 {
            add(
                format!("src/nested/worker{i}.ts"),
                format!("export function f{i}() {{}}"),
            );
            imports.push_str(&format!("import {{ f{i} }} from './worker{i}';\n"));
        }
        add("src/nested/main.ts".into(), imports);
        let mut configs = BTreeMap::new();
        DIRECTORY_READS.with(|n| n.set(0));
        assert!(
            !scan_ts_inventory(&fixture.0, &mut hashes, &mut files, &mut configs)
                .unwrap()
                .0
        );
        assert_eq!(
            DIRECTORY_READS.with(Cell::get),
            3,
            "enumerate root/src/nested once, not once for every import target"
        );
        assert!(
            !scan_ts_inventory(&fixture.0, &mut hashes, &mut files, &mut configs)
                .unwrap()
                .0
        );
        assert_eq!(
            DIRECTORY_READS.with(Cell::get),
            6,
            "a new refresh must re-enumerate directories"
        );
    }

    #[test]
    fn verified_sources_are_not_rehashed_until_metadata_changes() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "cgrx-source-fingerprint-cache-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&fixture.0).unwrap();
        let source = "export const value = 1;";
        fs::write(fixture.0.join("target.ts"), source).unwrap();
        let hash = Hash32(*blake3::hash(source.as_bytes()).as_bytes());
        let mut files = BTreeMap::from([(
            "target.ts".to_owned(),
            StoredTsFileFacts {
                source_hash: hash,
                facts: TsFileFacts::parse("target.ts", source.as_bytes()),
                inventory_only: false,
            },
        )]);
        let mut hashes = BTreeMap::from([("target.ts".to_owned(), hash)]);
        let mut configs = BTreeMap::new();
        let mut fingerprints = BTreeMap::new();

        SOURCE_READS.with(|count| count.set(0));
        for _ in 0..2 {
            let (_, invalid) = scan_ts_inventory_cached(
                &fixture.0,
                &mut hashes,
                &mut files,
                &mut configs,
                &mut fingerprints,
            )
            .unwrap();
            assert!(invalid.is_empty());
        }
        assert_eq!(SOURCE_READS.with(Cell::get), 1);

        fs::write(fixture.0.join("target.ts"), "export const value = 2;").unwrap();
        let (_, invalid) = scan_ts_inventory_cached(
            &fixture.0,
            &mut hashes,
            &mut files,
            &mut configs,
            &mut fingerprints,
        )
        .unwrap();
        assert_eq!(SOURCE_READS.with(Cell::get), 2);
        assert_eq!(invalid.len(), 1);
        assert_eq!(invalid[0].0, "target.ts");
    }
    #[test]
    fn cached_directory_identity_rechecks_case_and_symlink_changes() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "cgrx-dir-mutation-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(fixture.0.join("src")).unwrap();
        fs::write(fixture.0.join("src/worker.ts"), "export function run() {}").unwrap();
        let mut cache = TsDirectoryCache::default();
        assert!(ts_path_is_plain(
            &fixture.0,
            Path::new("src/worker.ts"),
            &mut cache
        ));
        fs::rename(
            fixture.0.join("src/worker.ts"),
            fixture.0.join("src/temp.ts"),
        )
        .unwrap();
        fs::rename(
            fixture.0.join("src/temp.ts"),
            fixture.0.join("src/Worker.ts"),
        )
        .unwrap();
        assert!(!ts_path_is_plain(
            &fixture.0,
            Path::new("src/worker.ts"),
            &mut cache
        ));
        assert!(ts_path_is_plain(
            &fixture.0,
            Path::new("src/Worker.ts"),
            &mut cache
        ));
        fs::rename(fixture.0.join("src"), fixture.0.join("real")).unwrap();
        std::os::unix::fs::symlink("real", fixture.0.join("src")).unwrap();
        assert!(!ts_path_is_plain(
            &fixture.0,
            Path::new("src/Worker.ts"),
            &mut cache
        ));
    }

    #[test]
    fn missing_directory_can_be_created_without_reusing_absence() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "cgrx-dir-missing-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&fixture.0).unwrap();
        let mut cache = TsDirectoryCache::default();
        assert!(!ts_path_is_plain(
            &fixture.0,
            Path::new("src/worker.ts"),
            &mut cache
        ));
        fs::create_dir(fixture.0.join("src")).unwrap();
        fs::write(fixture.0.join("src/worker.ts"), "export function run() {}").unwrap();
        assert!(ts_path_is_plain(
            &fixture.0,
            Path::new("src/worker.ts"),
            &mut cache
        ));
    }
}
