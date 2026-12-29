//! Bounded impact evidence is a review aid, never a confirmed defect.
use cgrx_cli::{RiskBaseline, Runtime};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
const BASE: &str = "fn target() -> u32 { 1 }\nfn caller() { target(); }\n";
const CHANGED: &str = "// moved callsite\nfn target() -> u32 { 222 }\nfn caller() { target(); }\n";

#[test]
fn generated_memory_only_does_not_make_reviews_partial() {
    let fixture = Fixture::with_files(&[("main.rs", BASE)]);
    let dir = fixture.root.join(".cgrx");
    fs::create_dir_all(dir.join("memory/decisions")).unwrap();
    fs::write(dir.join("memory/agent.mv2"), "generated").unwrap();
    fs::write(dir.join("WRITER.lock"), "").unwrap();
    assert_eq!(fixture.scan(10)["unindexed_changed_paths"], json!([]));
    fs::write(dir.join("swift-compiler.json"), "{}").unwrap();
    assert_eq!(
        fixture.scan(10)["unindexed_changed_paths"],
        json!([".cgrx/"])
    );
}

#[test]
fn unsupported_worktree_changes_are_explicit_risk_gaps() {
    let mut fixture = Fixture::with_files(&[
        ("main.rs", BASE),
        ("dsp.cpp", "int process() { return 1; }\n"),
        ("legacy.rb", "def process; 1; end\n"),
        ("view.swift", "func render() -> Int { 1 }\n"),
    ]);
    fs::write(
        fixture.root.join("dsp.cpp"),
        "int process() { return 2; }\n",
    )
    .unwrap();
    fs::write(
        fixture.root.join("view.swift"),
        "func render() -> Int { 2 }\n",
    )
    .unwrap();
    fixture.runtime.refresh(&fixture.root).unwrap();
    fs::write(fixture.root.join("legacy.rb"), "def process; 2; end\n").unwrap();

    let result = fixture.scan(10);
    // C++ and Swift are indexed; Ruby remains an explicit coverage gap.
    assert_eq!(result["changed_path_count"], 2);
    assert_eq!(result["unindexed_changed_path_count"], 1);
    assert_eq!(result["unindexed_changed_paths"], json!(["legacy.rb"]));
    assert_eq!(result["partial"], true);
    assert!(
        result["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["path"] == "legacy.rb" && gap["code"] == "UNINDEXED_CHANGED_PATH")
    );

    fs::write(
        fixture.root.join("dsp.cpp"),
        "int process() { return 1; }\n",
    )
    .unwrap();
    fs::write(
        fixture.root.join("view.swift"),
        "func render() -> Int { 1 }\n",
    )
    .unwrap();
    fixture.runtime.refresh(&fixture.root).unwrap();
    fs::write(fixture.root.join("legacy.rb"), "def process; 1; end\n").unwrap();
    let restored = fixture.scan(10);
    assert_eq!(restored["unindexed_changed_path_count"], 0);
    assert_eq!(restored["unindexed_changed_paths"], json!([]));
}
struct Fixture {
    root: PathBuf,
    runtime: Runtime,
    baseline: RiskBaseline,
}
impl Fixture {
    fn new() -> Self {
        Self::with_source(BASE)
    }
    fn with_source(source: &str) -> Self {
        Self::with_files(&[("main.rs", source)])
    }
    fn with_files(files: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "cgrx-risk-explain-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let root = dir.join("repo");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for (path, source) in files {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), source).unwrap();
        }
        for args in [
            vec!["init", "-q"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&root)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        Runtime::index(&root, &dir.join("state")).unwrap();
        let runtime = Runtime::open(&dir.join("state")).unwrap();
        let baseline = runtime.risk_baseline();
        Self {
            root,
            runtime,
            baseline,
        }
    }
    fn change(&mut self, source: &str) {
        fs::write(self.root.join("main.rs"), source).unwrap();
        self.runtime.refresh(&self.root).unwrap();
    }
    fn scan(&self, limit: usize) -> Value {
        self.runtime
            .scan_risks(&self.baseline, &self.root, limit)
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.root.parent().unwrap());
    }
}

#[test]
fn impact_exposes_current_callsite_not_baseline_span() {
    let mut f = Fixture::new();
    f.change(CHANGED);
    let result = f.scan(20);
    assert_eq!(result["findings"], json!([]));
    assert_eq!(result["impacts"].as_array().unwrap().len(), 1, "{result}");
    let impact = &result["impacts"][0];
    assert_eq!(impact["severity"], "info");
    assert_eq!(impact["confidence"], "candidate");
    assert_eq!(impact["caller"]["symbol"], "caller");
    assert_eq!(impact["changed_target"]["symbol"], "target");
    let edge = &impact["current_edge"];
    assert!(edge.is_object(), "missing current callsite proof: {impact}");
    assert_eq!(edge["path"], "main.rs");
    assert_eq!(edge["confidence"], "PROVEN");
    assert_eq!(
        edge["source_hash"],
        json!(blake3::hash(CHANGED.as_bytes()).to_hex().to_string())
    );
    let start = edge["span"]["start"].as_u64().unwrap() as usize;
    let end = edge["span"]["end"].as_u64().unwrap() as usize;
    assert_eq!(&CHANGED[start..end], "target()");
    assert_ne!(edge["span"], impact["base_edge"]["span"]);
    assert_ne!(edge["source_hash"], impact["base_edge"]["source_hash"]);
    assert_eq!(edge["source_hash"], impact["current_source_hash"]);
    assert_eq!(f.scan(20), result, "deterministic repeated scan");
}

#[test]
fn no_impact_when_live_call_was_removed() {
    let mut f = Fixture::new();
    f.change("fn target() -> u32 { 222 }\nfn caller() {}\n");
    assert_eq!(f.scan(20)["impacts"], json!([]));
}

#[test]
fn no_impact_for_unchanged_target() {
    let f = Fixture::new();
    assert_eq!(f.scan(20)["impacts"], json!([]));
}

#[test]
fn stale_disk_source_suppresses_impact_proof() {
    let mut f = Fixture::new();
    f.change(CHANGED);
    fs::write(f.root.join("main.rs"), BASE).unwrap();
    let result = f.scan(20);
    assert_eq!(result["impacts"], json!([]));
    assert_eq!(result["partial"], true);
    assert!(
        result["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["code"] == "SOURCE_UNVERIFIED_OR_BUDGET")
    );
}

const TEST_CHAIN: &str = "fn target() -> u32 { 1 }\nfn caller() { target(); }\nfn test_feature() { caller(); }\nfn test_unrelated() {}\n";

#[test]
fn verification_plan_selects_two_hop_test_with_proofs_not_execution() {
    let mut f = Fixture::with_source(TEST_CHAIN);
    f.change(&TEST_CHAIN.replace("{ 1 }", "{ 2 }"));
    let r = f.scan(20);
    let p = &r["verification_plan"];
    assert_eq!(p["execution_status"], "not_run", "{r}");
    let tests = p["related_tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1, "{r}");
    assert_eq!(tests[0]["symbol"], "test_feature");
    assert_eq!(tests[0]["selection"], "test_convention_candidate");
    assert_eq!(tests[0]["call_chain"].as_array().unwrap().len(), 2);
    assert_eq!(tests[0]["reach"]["status"], "proven_call_path");
    assert_eq!(tests[0]["reach"]["call_depth"], 2);
    assert_eq!(tests[0]["reach"]["behavioral_coverage"], "unknown");
    for proof in tests[0]["call_chain"].as_array().unwrap() {
        assert_eq!(proof["confidence"], "PROVEN");
    }
    assert_eq!(p["max_call_depth"], 2);
    assert_eq!(p["complete_test_suite"], false);
    assert_eq!(p["test_reach"][0]["impact_index"], 0);
    assert_eq!(p["test_reach"][0]["status"], "candidate_paths_found");
    assert_eq!(p["test_reach"][0]["candidate_test_indexes"], json!([0]));
    assert_eq!(p["test_reach"][0]["min_call_depth"], 2);
    assert_eq!(p["test_reach"][0]["max_call_depth"], 2);
    assert_eq!(p["test_reach"][0]["behavioral_coverage"], "unknown");
    assert_eq!(f.scan(20), r);
    let plan = &r["change_plan"];
    assert_eq!(plan["algorithm"], "change_missions_v1");
    assert_eq!(plan["llm_used"], false);
    assert_eq!(plan["status"], "candidate_plan");
    assert_eq!(plan["missions"].as_array().unwrap().len(), 1, "{r}");
    let mission = &plan["missions"][0];
    assert_eq!(mission["kind"], "changed_dependency");
    assert_eq!(mission["impact_indexes"], json!([0]));
    assert_eq!(mission["related_test_indexes"], json!([0]));
    assert_eq!(mission["parallel_group"], 0);
    assert_eq!(mission["blocked_by_gaps"], false);
    assert_eq!(mission["steps"][0]["action"], "inspect_changed_target");
    assert_eq!(mission["steps"][1]["action"], "review_proven_callers");
    assert_eq!(mission["steps"][2]["action"], "run_candidate_tests");
    assert_eq!(
        plan["agent_handoff"]["schema_version"],
        "cgrx.agent.change-missions.v1"
    );
    assert_eq!(plan["agent_handoff"]["llm_used"], false);
    assert_eq!(plan["agent_handoff"]["snapshot"], r["snapshot"]);
}

#[test]
fn change_missions_group_impacts_and_parallelize_disjoint_paths_deterministically() {
    let a = "def target_a():\n    return 1\ndef caller_a():\n    return target_a()\ndef test_a():\n    caller_a()\n";
    let b = "def target_b():\n    return 1\ndef caller_b():\n    return target_b()\ndef test_b():\n    caller_b()\n";
    let mut f = Fixture::with_files(&[("a.py", a), ("b.py", b)]);
    fs::write(f.root.join("a.py"), a.replacen("return 1", "return 2", 1)).unwrap();
    fs::write(f.root.join("b.py"), b.replacen("return 1", "return 3", 1)).unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let result = f.scan(20);
    let plan = &result["change_plan"];
    assert_eq!(plan["totals"]["missions"], 2, "{result}");
    assert_eq!(plan["totals"]["parallel_groups"], 1, "{result}");
    assert_eq!(plan["execution_order"][0].as_array().unwrap().len(), 2);
    assert!(
        plan["missions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mission| mission["parallel_group"] == 0
                && mission["depends_on"] == json!([])
                && mission["blocked_by_gaps"] == false),
        "{result}"
    );
    assert_eq!(f.scan(20), result);
}

#[test]
fn change_mission_groups_multiple_callers_of_one_target() {
    let source = "fn target() -> u32 { 1 }\nfn caller_a() { target(); }\nfn caller_b() { target(); }\nfn test_a() { caller_a(); }\nfn test_b() { caller_b(); }\n";
    let mut f = Fixture::with_source(source);
    f.change(&source.replace("{ 1 }", "{ 2 }"));
    let result = f.scan(20);
    let missions = result["change_plan"]["missions"].as_array().unwrap();
    assert_eq!(result["impacts"].as_array().unwrap().len(), 2, "{result}");
    assert_eq!(missions.len(), 1, "{result}");
    assert_eq!(missions[0]["impact_indexes"], json!([0, 1]));
    assert_eq!(missions[0]["related_test_indexes"], json!([0, 1]));
}

#[test]
fn change_mission_keeps_path_specific_coverage_blockers_and_review_only_changes() {
    let mut f = Fixture::with_source(DYNAMIC_NEIGHBOR);
    f.change(&DYNAMIC_NEIGHBOR.replace("{ 1 }", "{ 2 }"));
    let result = f.scan(20);
    let missions = result["change_plan"]["missions"].as_array().unwrap();
    assert_eq!(missions.len(), 1, "{result}");
    assert_eq!(missions[0]["blocked_by_gaps"], true);
    assert!(
        missions[0]["blocking_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["path"] == "main.rs" && gap["code"] == "DYNAMIC_DISPATCH")
    );

    let mut review_only = Fixture::with_source("fn untouched() {}\n");
    review_only.change("fn newly_added() {}\n");
    let result = review_only.scan(20);
    assert_eq!(result["impacts"], json!([]));
    assert_eq!(result["findings"], json!([]));
    assert_eq!(
        result["change_plan"]["missions"][0]["kind"],
        "review_changed_path"
    );
    assert_eq!(
        result["change_plan"]["missions"][0]["change_paths"],
        json!(["main.rs"])
    );
}

#[test]
fn verification_plan_direct_test_and_limit_are_explicit() {
    let source = "fn target() -> u32 { 1 }\nfn test_a() { target(); }\nfn test_b() { target(); }\n";
    let mut f = Fixture::with_source(source);
    f.change(&source.replace("{ 1 }", "{ 2 }"));
    let r = f.scan(1);
    assert_eq!(
        r["verification_plan"]["related_tests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(r["verification_plan"]["partial"], true);
    assert_eq!(
        r["verification_plan"]["related_tests"][0]["call_chain"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn verification_plan_no_test_is_unknown_not_no_tests_exist() {
    let mut f = Fixture::new();
    f.change(CHANGED);
    let r = f.scan(20);
    assert_eq!(r["verification_plan"]["related_tests"], json!([]));
    assert_eq!(
        r["verification_plan"]["test_discovery"],
        "no_candidates_in_bounded_graph"
    );
    assert_eq!(r["verification_plan"]["complete_test_suite"], false);
    assert_eq!(r["verification_plan"]["review_impacts"], json!([0]));
    assert_eq!(
        r["verification_plan"]["test_reach"][0]["status"],
        "no_candidate_in_bounded_graph"
    );
    assert_eq!(
        r["verification_plan"]["test_reach"][0]["candidate_test_indexes"],
        json!([])
    );
    assert_eq!(
        r["verification_plan"]["test_reach"][0]["behavioral_coverage"],
        "unknown"
    );
}

#[test]
fn verification_plan_test_reach_covers_every_supported_language() {
    let cases = [
        (
            "feature.test.ts",
            "function target() { return 1; }\nfunction verifiesFeature() { target(); }\n",
            "return 1",
            "return 2",
            "verifiesFeature",
        ),
        (
            "feature_test.go",
            "package feature\nfunc target() int { return 1 }\nfunc TestFeature() { target() }\n",
            "return 1",
            "return 2",
            "TestFeature",
        ),
        (
            "test_feature.py",
            "def target():\n    return 1\ndef test_feature():\n    target()\n",
            "return 1",
            "return 2",
            "test_feature",
        ),
        (
            "feature.rs",
            "fn target() -> u32 { 1 }\nfn test_feature() { target(); }\n",
            "{ 1 }",
            "{ 2 }",
            "test_feature",
        ),
        (
            "FeatureTest.java",
            "final class FeatureTest { int target() { return 1; } void verifiesFeature() { target(); } }\n",
            "return 1",
            "return 2",
            "verifiesFeature",
        ),
    ];
    for (path, source, needle, replacement, expected_symbol) in cases {
        let mut f = Fixture::with_files(&[(path, source)]);
        fs::write(f.root.join(path), source.replacen(needle, replacement, 1)).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.scan(20);
        assert_eq!(
            r["verification_plan"]["related_tests"][0]["symbol"], expected_symbol,
            "{path}: {r}"
        );
        assert_eq!(
            r["verification_plan"]["related_tests"][0]["reach"]["status"], "proven_call_path",
            "{path}: {r}"
        );
        assert_eq!(
            r["verification_plan"]["test_reach"][0]["status"], "candidate_paths_found",
            "{path}: {r}"
        );
    }
}

#[test]
fn verification_plan_never_reuses_stale_test_source() {
    let mut f = Fixture::with_source(TEST_CHAIN);
    f.change(&TEST_CHAIN.replace("{ 1 }", "{ 2 }"));
    fs::write(f.root.join("main.rs"), "// changed after refresh\n").unwrap();
    let r = f.scan(20);
    assert_eq!(r["verification_plan"]["related_tests"], json!([]));
    assert_eq!(r["verification_plan"]["partial"], true);
}

#[test]
fn verification_plan_caps_test_fanout_independently_of_impacts() {
    let source = "fn target() -> u32 { 1 }\nfn caller() { target(); }\nfn test_a() { caller(); }\nfn test_b() { caller(); }\n";
    let mut f = Fixture::with_source(source);
    f.change(&source.replace("{ 1 }", "{ 2 }"));
    let r = f.scan(1);
    assert_eq!(r["impacts"].as_array().unwrap().len(), 1);
    assert_eq!(
        r["verification_plan"]["related_tests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(r["verification_plan"]["truncated"], true);
    assert!(
        r["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "VERIFICATION_PLAN_LIMIT")
    );
}

#[test]
fn verification_plan_does_not_select_disconnected_test() {
    let mut f = Fixture::with_source(TEST_CHAIN);
    f.change("fn target() -> u32 { 2 }\nfn caller() { target(); }\nfn test_feature() {}\nfn test_unrelated() {}\n");
    let r = f.scan(20);
    assert_eq!(r["verification_plan"]["related_tests"], json!([]));
}

#[test]
fn verification_plan_removal_routes_to_finding_review_without_test_claim() {
    let mut f = Fixture::new();
    f.change("fn caller() { target(); }\n");
    let r = f.scan(20);
    assert_eq!(r["findings"].as_array().unwrap().len(), 1);
    assert_eq!(r["verification_plan"]["review_findings"], json!([0]));
    assert_eq!(r["verification_plan"]["related_tests"], json!([]));
    assert_eq!(r["verification_plan"]["review_changed_paths"], true);
    assert_eq!(
        r["change_plan"]["missions"][0]["kind"],
        "retained_call_candidate"
    );
    assert_eq!(
        r["change_plan"]["missions"][0]["finding_indexes"],
        json!([0])
    );
    assert_eq!(
        r["change_plan"]["missions"][0]["steps"][0]["action"],
        "inspect_retained_call"
    );
}

#[test]
fn verification_plan_cross_file_test_source_is_verified() {
    let source = "mod checks;\nfn target() -> u32 { 1 }\nfn caller() { target(); }\n";
    let checks = "fn test_feature() { crate::caller(); }\n";
    let mut f = Fixture::with_files(&[
        (
            "Cargo.toml",
            "[package]\nname=\"review-fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        ),
        ("src/lib.rs", source),
        ("src/checks.rs", checks),
    ]);
    fs::write(f.root.join("src/lib.rs"), source.replace("{ 1 }", "{ 2 }")).unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let r = f.scan(20);
    assert_eq!(
        r["verification_plan"]["related_tests"][0]["path"], "src/checks.rs",
        "{r}"
    );
    fs::write(f.root.join("src/checks.rs"), "fn test_feature() {}\n").unwrap();
    let stale = f.scan(20);
    assert_eq!(stale["verification_plan"]["related_tests"], json!([]));
    assert_eq!(stale["verification_plan"]["partial"], true);
    assert!(
        stale["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["path"] == "src/checks.rs" && g["code"] == "SOURCE_UNVERIFIED_OR_BUDGET")
    );
}

const DYNAMIC_NEIGHBOR: &str = "fn target() -> u32 { 1 }\nfn caller() { target(); }\nfn test_feature() { caller(); }\ntrait Service { fn run(&self); }\nfn unrelated(service: &dyn Service) { service.run(); }\n";

#[test]
fn unchanged_dispatch_still_blocks_a_matching_changed_target() {
    let source =
        "trait Service { fn run(&self) -> u32 { 1 } }\nfn call(s: &dyn Service) { s.run(); }\n";
    let mut f = Fixture::with_source(source);
    f.change(&source.replace("{ 1 }", "{ 2 }"));
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert!(
        r["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "DYNAMIC_DISPATCH"),
        "{r}"
    );
}

#[test]
fn review_distinguishes_unchanged_dynamic_neighbors_from_edited_calls() {
    let mut f = Fixture::with_source(DYNAMIC_NEIGHBOR);
    f.change(&DYNAMIC_NEIGHBOR.replace("{ 1 }", "{ 222 }"));
    let review = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(review["partial"], false, "{review}");
    assert_eq!(review["site_coverage"]["unchanged_dynamic"], 1);
    assert_eq!(review["site_coverage"]["remaining_dynamic"], 0);
    assert_eq!(f.scan(20)["partial"], true);
    f.change(&DYNAMIC_NEIGHBOR.replace("service.run();", "service.run(); service.run();"));
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(r["site_coverage"]["remaining_dynamic"], 2);
    assert_eq!(r["partial"], true);
    assert!(
        r["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "DYNAMIC_DISPATCH")
    );
}

#[test]
fn swift_review_retries_semicolons_and_nil_coalescing_without_hiding_bad_syntax() {
    let path = "View.swift";
    let mut f = Fixture::with_files(&[(path, "struct View {}\n")]);
    for body in [
        "struct View { static let small: Int = 1; static let big: Int = 2 }\n",
        "func update() {\n    draft.name = sender.item?.value as? String ?? draft.name\n}\n",
        "func update() {\n let label = table.makeView(owner: self) as? Label ?? Label(frame: .zero)\n}\n",
        "func update() {\n let label = table.makeView(owner: self)\n    as? Label ?? Label(frame: .zero)\n}\n",
        "func version() -> String {\n Bundle.main.object(forInfoDictionaryKey: \"Version\") as? String ?? \"\"\n}\n",
    ] {
        fs::write(f.root.join(path), body).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
        assert_eq!(r["parser_error_ranges"], json!([]), "{r}");
    }
    fs::write(f.root.join(path), "func update() {\n let x = ;\n}\n").unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(r["partial"], true);
    assert!(!r["parser_error_ranges"].as_array().unwrap().is_empty());
}

#[test]
fn unchanged_overloads_do_not_block_a_separate_edit() {
    let path = "effect.cpp";
    let source = "int render(int x) { return svc.run(x); }\nint render(double x) { return svc.run(x); }\nint level() { return 1; }\n";
    let mut f = Fixture::with_files(&[(path, source)]);
    for (after, partial) in [
        (source.replace("return 1", "return 2"), false),
        (format!("// prefix\n{source}"), false),
        (
            format!("// prefix\n{}", source.replacen("run(x)", "run(2)", 1)),
            true,
        ),
        (source.replacen("run(x)", "run(2)", 1), true),
    ] {
        fs::write(f.root.join(path), after).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
        assert_eq!(r["partial"], partial, "{r}");
        if !partial {
            assert_eq!(r["site_coverage"]["unchanged_dynamic"], 2);
        }
    }
}

#[test]
fn review_distinguishes_paging_from_lost_evidence() {
    let mut f = Fixture::with_source("fn one() { }\nfn two() { }\n");
    f.change("fn one() { let x=1; }\nfn two() { let y=2; }\n");
    let r = f.runtime.review_change(&f.baseline, &f.root, 1).unwrap();
    assert_eq!(r["pagination_only"], true, "{r}");
    assert_eq!(r["partial"], true);
}

#[test]
fn review_recovers_paired_linkage_guards_and_checks_both_string_branches() {
    let path = "interface.h";
    let mut f = Fixture::with_files(&[(path, "int run();\n")]);
    for (body, valid) in [
        (
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint run();\n#ifdef __cplusplus\n}\n#endif\n",
            true,
        ),
        (
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint run(;\n#ifdef __cplusplus\n}\n#endif\n",
            false,
        ),
        (
            "#ifdef LIB_NAMESPACE\nnamespace LIB_NAMESPACE {\n#elif defined(__cplusplus)\nextern \"C\" {\n#endif\nint run();\n#ifdef __cplusplus\n}\n#endif\n",
            true,
        ),
    ] {
        fs::write(f.root.join(path), body).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
        assert_eq!(
            r["parser_error_ranges"].as_array().unwrap().is_empty(),
            valid,
            "{body}"
        );
    }
    let path = "log.cpp";
    let mut f = Fixture::with_files(&[(path, "void log() {}\n")]);
    for (tail, valid) in [("\"other\";", true), ("\"other\" + ;", false)] {
        let body = format!(
            "void log() {{\n out << \"result\"\n#ifdef FAST\n \"fast\";\n#else\n {tail}\n#endif\n}}\n"
        );
        fs::write(f.root.join(path), body).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
        assert_eq!(
            r["parser_error_ranges"].as_array().unwrap().is_empty(),
            valid,
            "{tail}"
        );
    }
}

#[test]
fn review_recovers_bounded_syntax_without_accepting_broken_bodies() {
    for (path, body) in [
        (
            "guard.c",
            "#ifdef LIB_NAMESPACE\nnamespace LIB_NAMESPACE {\n#endif\n#define FOR(i, min, max) for (size_t i = min; i < max; i++)\nvoid f(void) {\n FOR(i, 0, 3) { consume(i); }\n}\n#ifdef LIB_NAMESPACE\n}\n#endif\n",
        ),
        (
            "audio.h",
            "namespace dsp { template<class V>\nSIGNALSMITH_INLINE V real(const V &v) { return v; }\n}\n",
        ),
        (
            "audio.hpp",
            "unsigned mask(Event e) { const unsigned bit = (unsigned(e.channel & 15U) << 7) | unsigned(e.pitch & 127U); return bit; }\n",
        ),
        (
            "loop.c",
            "#define FOR(i, min, max) for (size_t i = min; i < max; i++)\nvoid f(void) {\n FOR(i, 0, 3) { consume(i); }\n}\n",
        ),
        (
            "typed.c",
            "#define FOR_T(type, i, start, end) for (type i = (start); i < (end); i++)\n#define FOR(i, start, end) FOR_T(size_t, i, start, end)\nvoid f(void) {\n FOR (i, 0, n) { consume(i); }\n FOR_T(int, j, 0, n) { consume(j); }\n}\n",
        ),
    ] {
        let mut f = Fixture::with_files(&[(path, "int base;\n")]);
        for (text, clean) in [
            (body.to_owned(), true),
            (format!("{body}int broken( {{"), false),
        ] {
            fs::write(f.root.join(path), text).unwrap();
            f.runtime.refresh(&f.root).unwrap();
            let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
            assert_eq!(
                r["parser_error_ranges"].as_array().unwrap().is_empty(),
                clean,
                "{path}"
            );
        }
    }
}

#[test]
fn review_keeps_unknown_or_invalid_loop_forms() {
    let path = "loop.c";
    let mut f = Fixture::with_files(&[(path, "int base;\n")]);
    let known = "#define FOR(i, min, max) for (size_t i = min; i < max; i++)";
    for (definition, bounds) in [
        ("", "0, n"),
        ("#define FOR(i, min, max) other(i, min, max)", "0, n"),
        (known, "0, n +"),
        (known, "0, n, extra"),
    ] {
        let body =
            format!("{definition}\nvoid run(void) {{\n FOR(i, {bounds}) {{ consume(i); }}\n}}\n");
        fs::write(f.root.join(path), body).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
        assert!(
            !r["parser_error_ranges"].as_array().unwrap().is_empty(),
            "{definition} {bounds}"
        );
    }
}

#[test]
fn review_recovers_audio_sdk_and_empty_default_syntax() {
    let path = "effect.cpp";
    let mut f = Fixture::with_files(&[(path, "struct Effect {};\n")]);
    for body in [
        "Engine* JUCE_CALLTYPE createPluginFilter() { return nullptr; }\n",
        "struct Effect { Audio::Queue *PLUGIN_API insert(int key) override; };\n",
        "struct Effect { JUCE_DECLARE_NON_COPYABLE_WITH_LEAK_DETECTOR(Effect)\n};\n",
        "struct Effect { void render(const Options& options = {}); };\n",
    ] {
        fs::write(f.root.join(path), body).unwrap();
        f.runtime.refresh(&f.root).unwrap();
        let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
        assert_eq!(r["parser_error_ranges"], json!([]), "{body} {r}");
    }
}

#[test]
fn review_reparses_cpp_calling_conventions_but_keeps_real_errors() {
    let path = "effect.cpp";
    let mut f = Fixture::with_files(&[(path, "struct Effect {};\n")]);
    let body = "struct Effect { virtual int PLUGIN_API run() { return 1; } };\n";
    fs::write(f.root.join(path), body).unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(r["site_coverage"]["reparsed"], 1, "{r}");
    assert_eq!(r["parser_error_ranges"], json!([]));
    fs::write(f.root.join(path), format!("{body}int broken( {{")).unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(r["partial"], true);
    assert!(!r["parser_error_ranges"].as_array().unwrap().is_empty());
}

#[test]
fn positive_impact_survives_unrelated_dynamic_gap() {
    let mut f = Fixture::with_source(DYNAMIC_NEIGHBOR);
    f.change(&DYNAMIC_NEIGHBOR.replace("{ 1 }", "{ 2 }"));
    let r = f.scan(20);
    assert_eq!(r["partial"], true, "fixture must contain a real gap: {r}");
    assert!(
        r["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "DYNAMIC_DISPATCH")
    );
    assert_eq!(r["impacts"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["impacts"][0]["current_edge"]["confidence"], "PROVEN");
    assert_eq!(
        r["verification_plan"]["related_tests"][0]["symbol"],
        "test_feature"
    );
    assert_eq!(r["verification_plan"]["partial"], true);
    assert_eq!(r["verification_plan"]["execution_status"], "not_run");
}

#[test]
fn removed_target_still_abstains_with_dynamic_gap() {
    let mut f = Fixture::with_source(DYNAMIC_NEIGHBOR);
    f.change(&DYNAMIC_NEIGHBOR.replace("fn target() -> u32 { 1 }\n", ""));
    let r = f.scan(20);
    assert_eq!(r["partial"], true);
    assert_eq!(r["findings"], json!([]));
    assert_eq!(r["verification_plan"]["related_tests"], json!([]));
}

#[test]
fn positive_impact_requires_current_target_source_across_files() {
    let source = "mod worker; pub fn target() -> u32 { 1 }\n";
    let mut f = Fixture::with_files(&[
        (
            "Cargo.toml",
            "[package]\nname=\"target-proof\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        ),
        ("src/lib.rs", source),
        ("src/worker.rs", "fn test_feature() { crate::target(); }\n"),
    ]);
    fs::write(f.root.join("src/lib.rs"), source.replace("{ 1 }", "{ 2 }")).unwrap();
    f.runtime.refresh(&f.root).unwrap();
    assert_eq!(f.scan(20)["impacts"].as_array().unwrap().len(), 1);
    fs::write(f.root.join("src/lib.rs"), source).unwrap();
    let r = f.scan(20);
    assert_eq!(r["impacts"], json!([]));
    assert_eq!(r["partial"], true);
    assert!(
        r["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["path"] == "src/lib.rs" && g["code"] == "SOURCE_UNVERIFIED_OR_BUDGET")
    );
}

#[test]
#[cfg(unix)]
fn review_accounts_for_a_link_without_resolving_its_target() {
    let mut f = Fixture::with_source(BASE);
    std::os::unix::fs::symlink("../private_DO_NOT_PRINT", f.root.join("shortcut")).unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(r["file_evidence"][0]["basis"], "symlink");
    assert!(!r.to_string().contains("private_DO_NOT_PRINT"));
    assert_eq!(r["partial"], true);
}

#[test]
fn review_expands_untracked_directories_and_accounts_for_every_file() {
    let mut f = Fixture::with_files(&[("main.rs", BASE), (".gitignore", "*.ignored\n")]);
    fs::create_dir(f.root.join("extra")).unwrap();
    fs::write(f.root.join("extra/run.sh"), "private_value_DO_NOT_PRINT\n").unwrap();
    fs::write(f.root.join("extra/note.ignored"), "secret").unwrap();
    fs::write(f.root.join("main.rs"), "pub fn changed() {}\n").unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let r = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(r["unindexed_changed_paths"], json!(["extra/run.sh"]));
    assert_eq!(r["file_evidence"].as_array().unwrap().len(), 2);
    assert_eq!(r["file_evidence"][0]["basis"], "worktree_file");
    assert_eq!(r["file_evidence"][0]["bytes"], 27);
    assert_eq!(r["file_evidence"][1]["basis"], "git_numstat");
    assert_eq!(r["partial"], true);
    assert!(!r.to_string().contains("private_value_DO_NOT_PRINT"));
}

#[test]
fn independently_paged_gaps_do_not_repeat_inventory() {
    let mut f = Fixture::with_files(&[("a.rs", "fn a() {}\n"), ("z.json", "{}\n")]);
    fs::write(f.root.join("a.rs"), "fn a() { let _ = 1; }\n").unwrap();
    fs::write(f.root.join("z.json"), "[1]\n").unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let mut cursor = None;
    let mut paths = Vec::new();
    loop {
        let page = f
            .runtime
            .refreshed_analysis_page(&f.baseline, &f.root, 1, true, cursor.as_deref())
            .unwrap();
        for row in page["file_evidence"].as_array().unwrap() {
            paths.push(row["path"].as_str().unwrap().to_owned());
            if row["path"] == "z.json" {
                assert_eq!(row["structure"]["status"], "parsed");
            }
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(paths, ["a.rs", "z.json"]);
}

#[test]
fn review_pages_file_only_gaps_without_exposing_contents() {
    let workflow = ".github/workflows/ci.yml";
    let cmake = "CMakeLists.txt";
    let mut f = Fixture::with_files(&[(workflow, "name: old\n"), (cmake, "project(old)\n")]);
    for path in [workflow, cmake, "new.rb"] {
        fs::write(f.root.join(path), "private_value_DO_NOT_PRINT\n").unwrap();
    }
    f.runtime.refresh(&f.root).unwrap();

    let mut cursor = None;
    for (path, kind, basis) in [
        (workflow, "ci_workflow", "git_numstat"),
        (cmake, "cmake", "git_numstat"),
        ("new.rb", "unindexed", "path_only"),
    ] {
        let page = f
            .runtime
            .refreshed_analysis_page(&f.baseline, &f.root, 1, true, cursor.as_deref())
            .unwrap();
        assert_eq!(page["total_changes"], 0, "{page}");
        assert_eq!(page["coverage_gap_count"], 3, "{page}");
        assert_eq!(page["page_gap_count"], 0);
        assert_eq!(page["page_gaps"], json!([]));
        assert_eq!(page["coverage_gaps"][0]["path"], path, "{page}");
        assert_eq!(page["file_changes"][0]["path"], path, "{page}");
        assert_eq!(page["file_changes"][0]["kind"], kind, "{page}");
        assert_eq!(page["file_changes"][0]["basis"], basis, "{page}");
        assert_eq!(page["partial"], true, "{page}");
        let mut plan = json!({});
        f.runtime.populate_test_plan(&page, &mut plan, 1);
        assert_eq!(plan["file_checks"][0]["verification_status"], "unverified");
        assert_eq!(plan["coverage_gap_count"], 3);
        assert_eq!(plan["partial"], true);
        assert!(!page.to_string().contains("private_value_DO_NOT_PRINT"));
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert!(cursor.is_none());
}

#[test]
fn review_rejects_cursor_when_unindexed_paths_change() {
    let mut f = Fixture::with_files(&[("a.rb", "before"), ("b.rb", "before")]);
    for path in ["a.rb", "b.rb"] {
        fs::write(f.root.join(path), "after").unwrap();
    }
    f.runtime.refresh(&f.root).unwrap();
    let first = f
        .runtime
        .refreshed_analysis_page(&f.baseline, &f.root, 1, true, None)
        .unwrap();
    fs::write(f.root.join("c.rb"), "new").unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let error = f
        .runtime
        .refreshed_analysis_page(&f.baseline, &f.root, 1, true, first["next_cursor"].as_str())
        .unwrap_err();
    assert_eq!(error.code(), "cgrx.invalid_arguments");
}

#[test]
#[cfg(unix)]
fn review_reports_structural_evidence_for_tracked_and_untracked_files() {
    let workflow = ".github/workflows/ci.yml";
    let mut fixture = Fixture::with_files(&[(workflow, "name: old\n"), ("deleted.json", "{}\n")]);
    fs::write(fixture.root.join(workflow), "jobs:\n  private_marker: {}\n").unwrap();
    fs::write(
        fixture.root.join("config.json"),
        r#"{"private_marker":[1]}"#,
    )
    .unwrap();
    fs::write(fixture.root.join("invalid.json"), "{private_marker").unwrap();
    fs::remove_file(fixture.root.join("deleted.json")).unwrap();
    fixture.runtime.refresh(&fixture.root).unwrap();

    let mut report = fixture
        .runtime
        .refreshed_analysis_page(&fixture.baseline, &fixture.root, 20, true, None)
        .unwrap();
    assert_eq!(report["partial"], true);
    assert!(
        report["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| { gap["path"] == workflow && gap["code"] == "UNINDEXED_CHANGED_PATH" }),
        "gaps: {}",
        report["coverage_gaps"],
    );
    assert!(!report.to_string().contains("private_marker"));
    let evidence = report["file_evidence"].take();
    let row = |path| {
        evidence
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["path"] == path)
            .unwrap()
    };
    assert_eq!(row(workflow)["basis"], "git_numstat");
    assert_eq!(row(workflow)["structure"]["counts"]["mapping_lines"], 2);
    assert_eq!(row("config.json")["basis"], "worktree_file");
    assert_eq!(row("config.json")["structure"]["counts"]["object_keys"], 1);
    assert_eq!(row("invalid.json")["structure"]["status"], "invalid");
    assert_eq!(row("deleted.json")["structure"]["status"], "unavailable");
}

#[test]
fn review_precision_keeps_incidental_gaps_partial() {
    let mut f = Fixture::with_files(&[("README.md", "# Old\n"), ("deploy.sh", "echo old\n")]);
    fs::write(f.root.join("README.md"), "# Project\n").unwrap();
    fs::write(f.root.join("deploy.sh"), "echo deploy\n").unwrap();
    f.runtime.refresh(&f.root).unwrap();

    let review = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(review["partial"], true, "{review}");
    assert_eq!(review["status"], "partial", "{review}");
    assert_eq!(review["review_precision"]["incidental_gaps"], 1, "{review}");
    assert_eq!(review["review_precision"]["critical_gaps"], 1, "{review}");
    assert_eq!(
        review["coverage_gaps"][0]["criticality"], "incidental",
        "{review}"
    );
    assert_eq!(
        review["coverage_gaps"][1]["criticality"], "critical",
        "{review}"
    );

    let page = f.runtime.review_change(&f.baseline, &f.root, 1).unwrap();
    assert_eq!(page["review_precision"]["complete"], false, "{page}");
    assert_eq!(page["partial"], true, "{page}");

    fs::write(f.root.join("deploy.sh"), "echo old\n").unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let review = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(review["review_precision"]["critical_gaps"], 0, "{review}");
    assert_eq!(review["review_precision"]["incidental_gaps"], 1, "{review}");
    assert_eq!(review["partial"], true, "{review}");

    fs::write(f.root.join("README.md"), b"\0unknown").unwrap();
    f.runtime.refresh(&f.root).unwrap();
    let review = f.runtime.review_change(&f.baseline, &f.root, 20).unwrap();
    assert_eq!(review["review_precision"]["critical_gaps"], 1, "{review}");
    assert_eq!(review["review_precision"]["incidental_gaps"], 0, "{review}");
}
