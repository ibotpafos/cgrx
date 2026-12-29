use super::*;

fn check(path: &str, input: &str, code: &str) {
    let result = structure(Path::new(path), input);
    let observed = result["semantic"]["observations"].as_array().unwrap();
    let finding = observed.iter().find(|row| row["code"] == code).unwrap();
    assert_eq!(finding["count"], 1);
    assert!(!finding["review"].as_str().unwrap().is_empty());
    assert!(!result.to_string().contains("private_marker"));
    assert_eq!(result["semantic"]["scope"], "local_only");
}

#[test]
fn semantic_findings_are_anonymous_and_actionable() {
    check(
        "x.sh",
        "#!/usr/bin/env bash\necho private_marker",
        "path_resolved_shell",
    );
    check(
        ".github/workflows/x.yml",
        "name: private_marker\npermissions: write-all\njobs:\n  build: {}\n",
        "workflow_write_all",
    );
    check(
        "x.service",
        "[Service]\nUser=root\nExecStart=/private_marker\n",
        "service_explicit_root",
    );
    check(
        "CMakeLists.txt",
        "message([[execute_process(private_marker)]])\nexecute_process(COMMAND private_marker)\n",
        "cmake_process_call",
    );
    check(
        "package.json",
        r#"{"scripts":{"postinstall":"private_marker"}}"#,
        "npm_install_hook",
    );
    check(
        "Cargo.toml",
        "[package]\nbuild='private_marker'\n",
        "cargo_build_script",
    );
}

#[test]
fn semantic_checks_do_not_claim_unsupported_context() {
    for (path, input) in [
        ("other.yml", "permissions: write-all\n"),
        (
            ".github/workflows/x.yml",
            "name: |\n  permissions: write-all\n",
        ),
        (
            ".github/workflows/x.yml",
            "name: \"start\npermissions: write-all\nend\"\n",
        ),
        ("x.sh", "echo '#!/usr/bin/env bash'\n"),
        (
            "x.service",
            "[Unit]\nDescription=private_marker \\\n[Service]\nUser=root\n",
        ),
        ("x.service", "[Service]\nUser=root\nUser=nobody\n"),
        ("x.service", "[Service]\nUser=root \\\nprivate_marker\n"),
        ("CMakeLists.txt", "#[[\nexecute_process(private_marker)\n]]"),
        (
            "CMakeLists.txt",
            "message(\"\nexecute_process(private_marker)\n\")",
        ),
        ("CMakeLists.txt", "execute_process(private_marker"),
        (
            "package.json",
            r#"{"nested":{"scripts":{"postinstall":"private_marker"}}}"#,
        ),
        ("Cargo.toml", "[package]\nbuild=false\n"),
    ] {
        let result = structure(Path::new(path), input);
        assert!(
            result["semantic"]["observations"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "{path}: {result}"
        );
    }
}

#[test]
fn semantic_status_distinguishes_checked_limited_and_unavailable() {
    for (path, input, status) in [
        (
            ".github/workflows/x.yml",
            "on: push\npermissions: read-all\n",
            "checked",
        ),
        (
            ".github/workflows/x.yml",
            "---\npermissions: write-all\n",
            "limited",
        ),
        (
            "include.cmake",
            "include([=[private_marker]=])\n",
            "checked",
        ),
        (
            "include.cmake",
            "include([=[private_marker]] )\n",
            "limited",
        ),
    ] {
        let row = structure(Path::new(path), input);
        assert_eq!(row["semantic"]["status"], status, "{path}");
    }
    assert!(structure(Path::new("other.yml"), "permissions: write-all\n")["semantic"].is_null());
    assert!(structure(Path::new("package.json"), "{bad")["semantic"].is_null());
    check(
        "include.cmake",
        "InClUdE([=[private_marker]=])\n",
        "cmake_external_input_call",
    );
}

#[test]
fn observes_stylesheets_docs_and_explicit_swift_sources() {
    let css = structure(
        Path::new("app.css"),
        "/*\n@import ignored;\n*/\n@media (width > 20px) {\n}\n",
    );
    assert_eq!(css["counts"]["at_rule_lines"], 1);

    let doc = structure(
        Path::new("README.md"),
        "# Heading\n\n```sh\n# private_marker\n```\n",
    );
    assert_eq!(doc["counts"]["heading_lines"], 1);
    assert_eq!(doc["counts"]["fenced_blocks"], 1);

    let manifest = structure(
        Path::new("apps/macos/sources.txt"),
        "# ignored\napps/macos/private_marker.swift\napps/macos/private_marker.swift\n../outside.swift\n",
    );
    assert_eq!(manifest["counts"]["source_entry_lines"], 3);
    let observations = &manifest["semantic"]["observations"];
    assert_eq!(observations[0]["code"], "swift_sources_duplicate_entry");
    assert_eq!(observations[0]["count"], 1);
    assert_eq!(observations[1]["code"], "swift_sources_nonlocal_entry");
    assert_eq!(observations[1]["count"], 1);
    assert!(!manifest.to_string().contains("private_marker"));
    assert_eq!(
        structure(Path::new("other/sources.txt"), "file.swift")["status"],
        "unsupported"
    );
}
