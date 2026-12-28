//! Triage one impact snapshot without executing checks or refreshing again.
use super::super::{
    scan_helpers::{ScopedQuery, syntax_document},
    task_terms::test_document,
};
use super::*;

// Static wiring tests can mention a path without importing its symbols.
// Query tracked tests only, without invoking text conversion drivers.
fn literal_tests(root: &Path, path: &str) -> Vec<String> {
    let relative = path.rsplit_once("/src/").map_or_else(
        || path.strip_prefix("src/").unwrap_or(path),
        |(_, suffix)| suffix,
    );
    if !relative.contains('/') || relative.chars().any(char::is_control) {
        return Vec::new();
    }
    git_bytes(
        root,
        &[
            "grep",
            "--no-textconv",
            "--threads=1",
            "-l",
            "-z",
            "-F",
            "-e",
            relative,
            "--",
            "*.test.*",
            "*.spec.*",
        ],
    )
    .unwrap_or_default()
    .split(|b| *b == 0)
    .filter(|p| !p.is_empty())
    .filter_map(|p| std::str::from_utf8(p).ok().map(str::to_owned))
    .collect()
}

impl Runtime {
    // Keep file-level Git evidence distinct from graph coverage. Untracked
    // directories, binary blobs and parse failures cannot prove symbol changes.
    fn review_file_coverage(
        &self,
        root: &Path,
        report: &mut Value,
        limit: usize,
    ) -> Result<(), RuntimeError> {
        let changed: BTreeSet<_> = report["changed_paths"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let mut fallback: BTreeSet<_> = report["unindexed_changed_paths"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .filter(|p| !p.ends_with('/'))
            .collect();
        fallback.extend(
            changed
                .iter()
                .copied()
                .filter(|p| super::super::file_only_path(Path::new(p))),
        );
        for path in &self.stored.coverage.excluded_paths {
            if changed.contains(path.as_str()) {
                fallback.insert(path);
            }
        }
        let mut errors = Vec::new();
        for r in &self.stored.coverage.parser_error_ranges {
            if changed.contains(r.path.as_str()) {
                fallback.insert(&r.path);
                if errors.len() <= limit {
                    errors.push(json!({"path":r.path,"start":r.start,"end":r.end}));
                }
            }
        }
        let mut files = Vec::new();
        let base = report["base_revision"].as_str().unwrap();
        if !fallback.is_empty() && base != super::super::git_helpers::UNBORN_REVISION {
            let stats = git_bytes(
                root,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--numstat",
                    "-z",
                    base,
                    "--",
                ],
            )?;
            for record in stats.split(|b| *b == 0) {
                let Ok(row) = std::str::from_utf8(record) else {
                    continue;
                };
                let mut fields = row.splitn(3, '\t');
                let (Some(added), Some(deleted), Some(path)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                if fallback.contains(path) {
                    files.push(json!({"path":path,"basis":"git_numstat","added":added.parse::<u64>().ok(),"deleted":deleted.parse::<u64>().ok()}));
                    if files.len() > limit {
                        break;
                    }
                }
            }
        }
        if files.len() > limit || errors.len() > limit {
            report["truncated"] = json!(true);
            report["partial"] = json!(true);
            files.truncate(limit);
            errors.truncate(limit);
        }
        report["file_changes"] = json!(files);
        report["parser_error_ranges"] = json!(errors);
        Ok(())
    }

    pub fn review_change(
        &self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        let report = self.analyze_change_impact(baseline, root, limit)?;
        self.enrich_review(root, limit, report)
    }

    pub(super) fn enrich_review(
        &self,
        root: &Path,
        limit: usize,
        mut report: Value,
    ) -> Result<Value, RuntimeError> {
        self.review_file_coverage(root, &mut report, limit)?;
        let stored = &*self.stored;
        let mut reader = EvidenceReader {
            root,
            hashes: &stored.path_hashes,
            cache: BTreeMap::new(),
            bytes_left: EVIDENCE_BYTES,
        };
        let scope = Scope {
            include: vec![],
            exclude: vec![],
            relation_kinds: vec![RelationKind::Calls, RelationKind::Imports],
            max_depth: 1,
        };
        let mut query = ScopedQuery::for_task(stored, &scope, path_in_scope);
        let mut findings = Vec::new();
        for warning in report["warnings"].as_array().unwrap() {
            let mut item = warning.clone();
            item["confidence"] = json!("candidate");
            findings.push(item);
        }
        let mut gaps = BTreeSet::new();
        let mut pairs = BTreeSet::new();
        let mut incomplete = false;
        let mut extra_tests = BTreeSet::new();
        for change in report["changes"].as_array().unwrap() {
            let path = change["path"].as_str().unwrap();
            let symbol = change["symbol"].as_str().unwrap();
            if change["change"] == "removed" {
                findings.push(json!({"rule":"REMOVED_DEFINITION","path":path,"symbol":symbol,"confidence":"review","action":"check_consumers"}));
                continue;
            }
            let rows = query.matching_symbols(stored, symbol, Some(path));
            let [doc] = rows.as_slice() else {
                incomplete = true;
                continue;
            };
            if test_document(doc) {
                continue;
            }
            let line = reader.line(path, doc.span_start);
            incomplete |= line.is_none();
            let item = |rule: &str, action: &str, confidence: &str| json!({"rule":rule,"path":path,"symbol":symbol,"line":line,"confidence":confidence,"action":action});
            if change["review_contract"] == true {
                findings.push(item(
                    "CONTRACT_CHANGED",
                    "check_signature_and_consumers",
                    "review",
                ));
            }
            let incoming = query.incoming_arcs(stored, doc.node_id);
            let stem = Path::new(path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let hinted = report["tests"].as_array().unwrap().iter().any(|t| {
                let name = t["path"].as_str().unwrap().rsplit('/').next().unwrap();
                name.strip_prefix(stem).is_some_and(|suffix| {
                    suffix.starts_with(".test.")
                        || suffix.starts_with(".spec.")
                        || suffix.starts_with("_test.")
                })
            }) || incoming
                .iter()
                .any(|a| syntax_document(stored, a.source).is_some_and(test_document));
            if !hinted && gaps.insert(path) {
                let hints = if gaps.len() <= 3 {
                    literal_tests(root, path)
                } else {
                    Vec::new()
                };
                if hints.is_empty() {
                    findings.push(item(
                        "NO_TEST_HINT",
                        "look_for_regression_tests",
                        "heuristic",
                    ));
                } else {
                    extra_tests.extend(hints);
                }
            }
            // Only report reciprocal calls backed by graph edges. This is
            // a current dependency, not proof the change introduced it.
            for edge in query.outgoing_arcs(stored, doc.node_id) {
                if edge.kind != RelationKind::Calls {
                    continue;
                }
                let Some(other) = syntax_document(stored, edge.target) else {
                    continue;
                };
                if other.path.as_str() != path
                    && incoming
                        .iter()
                        .any(|e| e.kind == RelationKind::Calls && e.source == other.node_id)
                    && pairs.insert((
                        doc.node_id.min(other.node_id),
                        doc.node_id.max(other.node_id),
                    ))
                {
                    let mut row = item("RECIPROCAL_CALL", "check_dependency_direction", "graph");
                    row["other"] = json!({"path":other.path,"symbol":other.qualified_name});
                    findings.push(row);
                    break;
                }
            }
            if doc.search_text.len() >= 48
                && doc.semantic_fingerprint.is_some()
                && let Some(other) = stored.documents.iter().find(|d| {
                    d.node_id != doc.node_id
                        && d.provenance == "SYNTAX"
                        && d.semantic_fingerprint == doc.semantic_fingerprint
                        && !test_document(d)
                })
            {
                let mut row = item("SIMILAR_BODY", "compare_implementations", "candidate");
                row["other"] = json!({"path":other.path,"symbol":other.qualified_name});
                findings.push(row);
            }
        }
        let mut truncated = false;
        let tests = report["tests"].as_array_mut().unwrap();
        for path in extra_tests {
            if tests.iter().any(|t| t["path"] == path) {
                continue;
            }
            if tests.len() >= limit {
                truncated = true;
                break;
            }
            tests.push(json!({"path":path,"basis":"path_literal"}));
        }
        findings.sort_by_key(|f| match f["rule"].as_str() {
            Some("REMOVED_TARGET_RETAINED_CALL") => 0,
            Some("CONTRACT_CHANGED" | "REMOVED_DEFINITION") => 1,
            Some("NO_TEST_HINT") => 3,
            _ => 2,
        });
        if truncated || findings.len() > limit {
            findings.truncate(limit);
            report["truncated"] = json!(true);
            incomplete = true;
        }
        if incomplete {
            report["partial"] = json!(true);
        }
        report["findings"] = json!(findings);
        report["status"] = json!(if report["partial"] == true {
            "partial"
        } else if report["changed_path_count"] == 0 && report["unindexed_changed_path_count"] == 0 {
            "no_changes"
        } else {
            "review_required"
        });
        Ok(report)
    }
}
