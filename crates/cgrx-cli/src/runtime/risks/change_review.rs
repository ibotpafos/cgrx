//! Triage one impact snapshot without executing checks or refreshing again.
use super::super::{
    scan_helpers::{ScopedQuery, syntax_document},
    task_terms::test_document,
};
use super::*;

mod file_evidence;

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
    ) -> Result<bool, RuntimeError> {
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
            .collect();
        fallback.extend(changed.iter().copied().filter(|path| {
            let path = Path::new(path);
            super::super::file_only_path(path) || file_evidence::format(path).is_some()
        }));
        fallback.extend(
            report["coverage_gaps"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|gap| match gap["code"].as_str()? {
                    "UNINDEXED_CHANGED_PATH" | "EXCLUDED_PATH" | "PARSER_ERROR_RANGE" => {
                        gap["path"].as_str()
                    }
                    _ => None,
                }),
        );
        for path in &self.stored.coverage.excluded_paths {
            if changed.contains(path.as_str()) {
                fallback.insert(path);
            }
        }
        let mut errors = Vec::new();
        for r in &self.stored.coverage.parser_error_ranges {
            if report["site_coverage"]["cleared_parser_paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|p| p == &r.path))
            {
                continue;
            }
            if changed.contains(r.path.as_str()) || fallback.contains(r.path.as_str()) {
                fallback.insert(&r.path);
                if errors.len() <= limit {
                    errors.push(json!({"path":r.path,"start":r.start,"end":r.end}));
                }
            }
        }
        let mut counts = BTreeMap::new();
        let base = report["base_revision"].as_str().unwrap();
        let page: BTreeSet<_> = changed
            .iter()
            .copied()
            .chain(
                report["unindexed_changed_paths"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str),
            )
            .collect();
        let evidence_paths: BTreeSet<_> = page.union(&fallback).copied().collect();
        if !evidence_paths.is_empty() && base != super::super::git_helpers::UNBORN_REVISION {
            let mut args = vec![
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--numstat",
                "-z",
                base,
                "--",
            ];
            let fixed_args = args.len();
            args.extend(
                evidence_paths
                    .iter()
                    .copied()
                    .filter(|path| !path.ends_with('/')),
            );
            let stats = if args.len() > fixed_args {
                git_bytes(root, &args)?
            } else {
                Vec::new()
            };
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
                if evidence_paths.contains(path) {
                    counts.insert(
                        path.to_owned(),
                        (added.parse::<u64>().ok(), deleted.parse::<u64>().ok()),
                    );
                }
            }
        }
        let mut budget = EVIDENCE_BYTES;
        let reader = file_evidence::Reader::new(root);
        // Gap pages advance independently. Keep their Git counts for file_changes,
        // but emit inventory rows only on the owning path page.
        let evidence: Vec<_> = page
            .into_iter()
            .map(|path| {
                let stats = counts.get(path);
                let mut row = if stats.is_none() || fallback.contains(path) {
                    reader.observe(path, &mut budget)
                } else {
                    json!({})
                };
                if let Some((added, deleted)) = stats {
                    row["basis"] = json!("git_numstat");
                    row["added"] = json!(added);
                    row["deleted"] = json!(deleted);
                }
                row["path"] = json!(path);
                row
            })
            .collect();
        let files: Vec<_> = fallback.into_iter().map(|path| {
            let (kind, verification_hint) = if path.starts_with(".github/workflows/")
                && (path.ends_with(".yml") || path.ends_with(".yaml"))
            {
                ("ci_workflow", "Validate workflow syntax and review triggers, permissions, and affected jobs.")
            } else if Path::new(path).file_name().is_some_and(|name| name == "CMakeLists.txt")
                || path.ends_with(".cmake")
            {
                ("cmake", "Configure and build the affected targets, then run their tests.")
            } else if path.ends_with('/') {
                ("untracked_directory", "Review the untracked directory separately.")
            } else if changed.contains(path) {
                ("file", "Review the file and run the applicable repository checks.")
            } else {
                ("unindexed", "Review the file and run the applicable repository checks.")
            };
            let (basis, (added, deleted)) = counts.get(path).copied()
                .map_or(("path_only", (None, None)), |counts| ("git_numstat", counts));
            json!({"path":path,"basis":basis,"kind":kind,"added":added,"deleted":deleted,
                "verification_hint":verification_hint,"verification_status":"unverified"})
        }).collect();
        let omitted_errors = errors.len() > limit;
        if omitted_errors {
            report.as_object_mut().unwrap().remove("pagination_only");
            report["truncated"] = json!(true);
            report["partial"] = json!(true);
            errors.truncate(limit);
        }
        report["file_evidence"] = json!(evidence);
        report["file_changes"] = json!(files);
        report["parser_error_ranges"] = json!(errors);
        Ok(omitted_errors)
    }

    pub fn review_change(
        &self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        let report = self.scan_changes(baseline, root, limit, ScanMode::Review, None, None)?;
        self.enrich_review(root, limit, report)
    }

    pub(super) fn enrich_review(
        &self,
        root: &Path,
        limit: usize,
        mut report: Value,
    ) -> Result<Value, RuntimeError> {
        let mut incomplete = self.review_file_coverage(root, &mut report, limit)?;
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
            report.as_object_mut().unwrap().remove("pagination_only");
            report["partial"] = json!(true);
        }
        let text_paths: BTreeSet<_> = report["file_evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|file| file["binary"] == false)
            .filter_map(|file| file["path"].as_str().map(str::to_owned))
            .collect();
        let mut critical = 0;
        let mut incidental = 0;
        for field in ["coverage_gaps", "page_gaps"] {
            if let Some(gaps) = report[field].as_array_mut() {
                for gap in gaps {
                    // Only conventional root documentation has a low-risk path signal.
                    let documentation = matches!(
                        gap["path"].as_str(),
                        Some("README.md" | "CONTRIBUTING.md" | "CHANGELOG.md")
                    ) && matches!(
                        gap["code"].as_str(),
                        Some("EXCLUDED_PATH" | "UNINDEXED_CHANGED_PATH")
                    ) && gap["path"]
                        .as_str()
                        .is_some_and(|path| text_paths.contains(path));
                    gap["criticality"] = json!(if documentation {
                        incidental += 1;
                        "incidental"
                    } else {
                        critical += 1;
                        "critical"
                    });
                }
            }
        }
        let unresolved = incomplete
            || report["ambiguous_symbols"] == true
            || report["page_gap_count"].as_u64().unwrap_or(0)
                > report["page_gaps"].as_array().map_or(0, Vec::len) as u64
            || (report["truncated"] == true && report["next_cursor"].is_null())
            || (report["partial"] == true
                && report["next_cursor"].is_null()
                && report["coverage_gap_count"] == 0
                && critical + incidental == 0);
        // Counts cover emitted gap rows. Completeness refers to classification only.
        report["review_precision"] = json!({
            "critical_gaps": critical,
            "incidental_gaps": incidental,
            "unresolved": unresolved,
            "complete": !unresolved
                && report["next_cursor"].is_null()
                && report["coverage_gap_count"].as_u64().unwrap_or(0)
                    == report["coverage_gaps"].as_array().map_or(0, Vec::len) as u64,
        });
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
