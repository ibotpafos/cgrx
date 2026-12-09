use cgrx_capsule::Tokenizer;
use serde_json::{Value, json};

pub(super) fn model_visible_result(tool: &str, structured: &Value) -> Value {
    match tool {
        "scan_risks" => compact_risks(structured),
        "check_change_gates" => compact_change_gates(structured),
        "check_repository_gates" => compact_repository_gates(structured),
        "orient" => compact_orient(structured),
        "ingest_runtime_evidence" => compact_runtime_import(structured),
        "expand" => compact_expand(structured),
        "search_graph" => compact_search(structured),
        "get_outline" => compact_outline(structured),
        "get_architecture" => compact_architecture(structured),
        "trace_path" => compact_trace(structured),
        "find_usages" => compact_usages(structured),
        "suggest_refactors" => compact_refactors(structured),
        "get_code_snippet" => compact_snippet(structured),
        "check_index_coverage" => compact_coverage(structured),
        "check_framework_gates" => compact_framework_gates(structured),
        "check_security_gates" => compact_security_gates(structured),
        "status" => compact_status(structured),
        "memory_record" | "memory_update" => compact_memory_record(structured),
        "memory_record_batch" => compact_memory_batch(structured),
        "memory_forget" => compact_memory_forget(structured),
        "memory_recall" => compact_memory_recall(structured),
        _ => structured.clone(),
    }
}

pub(super) fn shorten_navigation_result(tool: &str, result: &mut Value) {
    match tool {
        "status" => {
            if let Some(status) = result.as_object_mut() {
                status.remove("refresh_timing");
            }
        }
        "search_graph" => {
            pack_search_paths(result);
        }
        _ => {}
    }
}

pub(super) fn evaluate_change_gates(scan: &Value, fail_on: &str, thresholds: [usize; 4]) -> Value {
    let finding_count = scan
        .get("findings")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let impact_count = scan
        .get("impacts")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let blocked = scan
        .pointer("/change_plan/totals/blocked")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let gaps = scan
        .get("coverage_gap_count")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let specs = [
        (
            "max_warning_findings",
            finding_count,
            thresholds[0],
            "error",
        ),
        ("max_blocked_missions", blocked, thresholds[1], "error"),
        ("max_coverage_gaps", gaps, thresholds[2], "error"),
        (
            "max_unverified_impacts",
            impact_count,
            thresholds[3],
            "warning",
        ),
    ];
    let rules = specs
        .iter()
        .map(|(rule, value, threshold, severity)| {
            json!({
                "rule":rule,
                "value":value,
                "threshold":threshold,
                "severity":severity,
                "status":if value > threshold {"breached"} else {"passed"}
            })
        })
        .collect::<Vec<_>>();
    let errors = rules
        .iter()
        .filter(|rule| rule["status"] == "breached" && rule["severity"] == "error")
        .count();
    let warnings = rules
        .iter()
        .filter(|rule| rule["status"] == "breached" && rule["severity"] == "warning")
        .count();
    let partial = scan.get("partial").and_then(Value::as_bool).unwrap_or(true);
    let verdict = if errors > 0 {
        "FAIL"
    } else if partial {
        "INCONCLUSIVE"
    } else if warnings > 0 {
        "WARN"
    } else {
        "PASS"
    };
    let would_block = match fail_on {
        "none" => false,
        "warning" => errors > 0 || warnings > 0 || partial,
        _ => errors > 0 || partial,
    };
    let failed_rules = rules
        .iter()
        .filter(|rule| rule["status"] == "breached")
        .map(|rule| rule["rule"].clone())
        .collect::<Vec<_>>();
    json!({
        "snapshot":scan.get("snapshot"),
        "base_revision":scan.get("base_revision"),
        "algorithm":"change_quality_gate_v1",
        "llm_used":false,
        "verdict":verdict,
        "would_block":would_block,
        "fail_on":fail_on,
        "rules":rules,
        "totals":{"errors":errors,"warnings":warnings},
        "partial":partial,
        "coverage_gaps":scan.get("coverage_gaps"),
        "coverage_gap_count":gaps,
        "change_plan":{
            "totals":scan.pointer("/change_plan/totals"),
            "execution_order":scan.pointer("/change_plan/execution_order")
        },
        "agent_handoff":{
            "schema_version":"cgrx.agent.change-quality-gate.v1",
            "algorithm":"change_quality_gate_v1",
            "llm_used":false,
            "snapshot":scan.get("snapshot"),
            "verdict":verdict,
            "would_block":would_block,
            "failed_rules":failed_rules,
            "finding_indexes":(0..finding_count).collect::<Vec<_>>(),
            "impact_indexes":(0..impact_count).collect::<Vec<_>>(),
            "change_mission_handoff":scan.pointer("/change_plan/agent_handoff"),
            "requirements":[
                "Revalidate the snapshot before acting on this gate.",
                "Inspect every referenced finding, impact, mission, and coverage gap.",
                "Record actual test execution separately; candidate tests are not execution proof."
            ]
        },
        "limitations":[
            "This gate evaluates bounded change evidence, not whole-program correctness.",
            "INCONCLUSIVE is distinct from PASS and remains blocking unless fail_on is none."
        ]
    })
}

pub(super) fn compact_change_gates(value: &Value) -> Value {
    json!({
        "at":snapshot_tag(value.get("snapshot")),
        "algorithm":value.get("algorithm"),
        "llm_used":value.get("llm_used"),
        "verdict":value.get("verdict"),
        "would_block":value.get("would_block"),
        "fail_on":value.get("fail_on"),
        "rules":value.get("rules"),
        "partial":value.get("partial"),
        "gaps":value.get("coverage_gap_count"),
        "agent_handoff":value.get("agent_handoff")
    })
}

pub(super) fn evaluate_repository_gates(
    architecture: &Value,
    fail_on: &str,
    thresholds: [usize; 5],
) -> Value {
    let package_cycles = architecture
        .pointer("/totals/cycles")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let max_package_fan_out = architecture
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|package| package.get("fan_out").and_then(Value::as_u64))
        .max()
        .unwrap_or(0) as usize;
    let max_symbol_fan_in = architecture
        .get("hotspots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|hotspot| hotspot.get("fan_in").and_then(Value::as_u64))
        .max()
        .unwrap_or(0) as usize;
    let unresolved_local_dependencies = [
        "/import_resolution/unresolved_local",
        "/reference_resolution/unresolved_local",
    ]
    .into_iter()
    .filter_map(|pointer| architecture.pointer(pointer).and_then(Value::as_u64))
    .sum::<u64>() as usize;
    let coverage_gaps = architecture
        .get("coverage_gap_count")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let specs = [
        ("max_package_cycles", package_cycles, thresholds[0], "error"),
        (
            "max_package_fan_out",
            max_package_fan_out,
            thresholds[1],
            "warning",
        ),
        (
            "max_symbol_fan_in",
            max_symbol_fan_in,
            thresholds[2],
            "warning",
        ),
        (
            "max_unresolved_local_dependencies",
            unresolved_local_dependencies,
            thresholds[3],
            "error",
        ),
        ("max_coverage_gaps", coverage_gaps, thresholds[4], "error"),
    ];
    let rules = specs
        .iter()
        .map(|(rule, value, threshold, severity)| {
            json!({
                "rule":rule,"value":value,"threshold":threshold,"severity":severity,
                "status":if value > threshold {"breached"} else {"passed"}
            })
        })
        .collect::<Vec<_>>();
    let errors = rules
        .iter()
        .filter(|rule| rule["status"] == "breached" && rule["severity"] == "error")
        .count();
    let warnings = rules
        .iter()
        .filter(|rule| rule["status"] == "breached" && rule["severity"] == "warning")
        .count();
    let partial = architecture
        .get("partial")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let verdict = if errors > 0 {
        "FAIL"
    } else if partial {
        "INCONCLUSIVE"
    } else if warnings > 0 {
        "WARN"
    } else {
        "PASS"
    };
    let would_block = match fail_on {
        "none" => false,
        "warning" => errors > 0 || warnings > 0 || partial,
        _ => errors > 0 || partial,
    };
    let failed_rules = rules
        .iter()
        .filter(|rule| rule["status"] == "breached")
        .map(|rule| rule["rule"].clone())
        .collect::<Vec<_>>();
    let cycle_count = architecture
        .get("cycles")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    json!({
        "snapshot":architecture.get("snapshot"),
        "algorithm":"repository_quality_gate_v1",
        "llm_used":false,
        "verdict":verdict,"would_block":would_block,"fail_on":fail_on,
        "rules":rules,"totals":{"errors":errors,"warnings":warnings},
        "partial":partial,
        "coverage_gaps":architecture.get("coverage_gaps"),
        "coverage_gap_count":coverage_gaps,
        "architecture_totals":architecture.get("totals"),
        "agent_handoff":{
            "schema_version":"cgrx.agent.repository-quality-gate.v1",
            "algorithm":"repository_quality_gate_v1","llm_used":false,
            "snapshot":architecture.get("snapshot"),"verdict":verdict,
            "would_block":would_block,"failed_rules":failed_rules,
            "cycle_indexes":(0..cycle_count).collect::<Vec<_>>(),
            "requirements":[
                "Revalidate the snapshot and gate policy before acting.",
                "Inspect referenced cycles, hotspots, unresolved dependencies, and coverage gaps.",
                "Treat observed maxima as lower bounds whenever architecture evidence is partial."
            ]
        },
        "limitations":[
            "The gate evaluates proven repository-local architecture and does not claim whole-program correctness.",
            "Package fan-out and symbol fan-in are graph metrics, not cyclomatic complexity.",
            "INCONCLUSIVE is distinct from PASS and remains blocking unless fail_on is none."
        ]
    })
}

pub(super) fn compact_repository_gates(value: &Value) -> Value {
    json!({
        "at":snapshot_tag(value.get("snapshot")),"algorithm":value.get("algorithm"),
        "llm_used":value.get("llm_used"),"verdict":value.get("verdict"),
        "would_block":value.get("would_block"),"fail_on":value.get("fail_on"),
        "rules":value.get("rules"),"partial":value.get("partial"),
        "gaps":value.get("coverage_gap_count"),"agent_handoff":value.get("agent_handoff")
    })
}

pub(super) fn compact_risks(value: &Value) -> Value {
    let findings = value
        .get("findings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            json!([
                item.get("rule"),
                item.get("path"),
                item.get("line"),
                item.get("caller"),
                item.pointer("/removed_target/path"),
                item.pointer("/removed_target/symbol")
            ])
        })
        .collect::<Vec<_>>();
    let impacts = value
        .get("impacts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            json!([
                item.pointer("/caller/path"),
                item.pointer("/caller/symbol"),
                item.pointer("/changed_target/path"),
                item.pointer("/changed_target/symbol"),
                item.get("line")
            ])
        })
        .collect::<Vec<_>>();
    let tests = value
        .pointer("/verification_plan/related_tests")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            json!([
                item.get("path"),
                item.get("symbol"),
                item.get("line"),
                item.get("impact_index"),
                item.pointer("/reach/call_depth"),
                item.get("execution_status")
            ])
        })
        .collect::<Vec<_>>();
    json!({
        "at":snapshot_tag(value.get("snapshot")),
        "base":value.get("base_revision"),
        "changed_paths":value.get("changed_paths"),
        "changed_path_count":value.get("changed_path_count"),
        "limitations":value.get("limitations"),
        "finding_cols":["rule","path","line","caller","removed_path","removed_symbol"],
        "findings":findings,
        "impact_cols":["caller_path","caller","target_path","target","line"],
        "impacts":impacts,
        "verification_plan":{
            "test_cols":["path","symbol","line","impact","depth","status"],
            "tests":tests,
            "discovery":value.pointer("/verification_plan/test_discovery"),
            "complete_suite":value.pointer("/verification_plan/complete_test_suite"),
            "execution_status":value.pointer("/verification_plan/execution_status"),
            "test_run_input":value.pointer("/verification_plan/test_run_input"),
            "truncated":value.pointer("/verification_plan/truncated")
        },
        "change_plan":{
            "algorithm":value.pointer("/change_plan/algorithm"),
            "llm_used":value.pointer("/change_plan/llm_used"),
            "totals":value.pointer("/change_plan/totals"),
            "execution_order":value.pointer("/change_plan/execution_order"),
            "agent_handoff":value.pointer("/change_plan/agent_handoff")
        },
        "partial":value.get("partial"),
        "gaps":value.get("coverage_gap_count"),
        "more_gaps":value.get("coverage_gaps_truncated"),
        "unindexed_changed_path_count":value.get("unindexed_changed_path_count"),
        "unindexed_changed_paths":value.get("unindexed_changed_paths")
            .and_then(Value::as_array).into_iter().flatten().take(12).collect::<Vec<_>>()
    })
}

pub(super) fn compact_runtime_import(value: &Value) -> Value {
    json!({
        "accepted":value.get("accepted"),
        "ambiguous":value.get("ambiguous"),
        "unresolved":value.get("unresolved"),
        "duplicate":value.get("duplicate"),
        "edges":value.get("edges"),
        "warnings":value.get("warnings"),
        "gaps":value.get("gaps").and_then(Value::as_array).into_iter().flatten().take(12).collect::<Vec<_>>()
    })
}

pub(super) fn compact_orient(value: &Value) -> Value {
    let snapshot = value
        .get("snapshot")
        .or_else(|| value.pointer("/rcc/snapshot"));
    let records = value
        .pointer("/compiled/packed/records")
        .or_else(|| value.pointer("/rcc/records"))
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |records| {
            records.iter().map(compact_record_row).collect()
        });
    let uncertainties = value
        .pointer("/compiled/obligations/uncertainties")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let residual = value
        .pointer("/compiled/residual")
        .or_else(|| value.pointer("/qbec/residual"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    json!({
        "at": snapshot_tag(snapshot),
        "status": value.pointer("/compiled/status").or_else(|| value.pointer("/qbec/status")),
        "cols": ["path", "start", "end", "text", "provenance"],
        "records": records,
        "n": records.len(),
        "budget": value.get("budget"),
        "gaps": uncertainties,
        "gap_kinds": compact_uncertainty_counts(value.pointer("/compiled/obligations/uncertainties")),
        "residual": residual,
        "next": value.get("next_handles"),
    })
}

pub(super) fn compact_expand(value: &Value) -> Value {
    let snapshot = value.get("snapshot");
    let records = value
        .get("records")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |records| {
            records.iter().map(compact_record_row).collect()
        });
    json!({
        "handle": value.get("handle"),
        "at": snapshot_tag(snapshot),
        "status": value.get("status"),
        "cols": ["path", "start", "end", "text", "provenance"],
        "records": records,
        "n": records.len(),
        "next": value.get("next_handles"),
        "budget": value.get("cumulative_budget"),
    })
}

pub(super) fn compact_search(value: &Value) -> Value {
    let include_ast = value.get("algorithm").and_then(Value::as_str) == Some("ast_grep_v1");
    let include_signature = value
        .get("include_signature")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_refs = value
        .get("matches")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.pointer("/symbol_ref").is_some())
        });
    let snapshot = value.get("snapshot");
    let rows: Vec<_> = value
        .get("matches")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let mut row = vec![
                item.get("symbol").cloned().unwrap_or(Value::Null),
                item.get("path").cloned().unwrap_or(Value::Null),
                item.pointer("/span/start").cloned().unwrap_or(Value::Null),
                item.pointer("/span/end").cloned().unwrap_or(Value::Null),
                item.get("callers").cloned().unwrap_or(Value::Null),
                item.get("callees").cloned().unwrap_or(Value::Null),
            ];
            if include_refs {
                row.push(item.get("symbol_ref").cloned().unwrap_or(Value::Null));
            }
            row.push(item.get("matched_by").cloned().unwrap_or(Value::Null));
            if include_signature {
                row.push(item.get("signature").cloned().unwrap_or(Value::Null));
            }
            if include_ast {
                row.push(item.get("ast_matches").cloned().unwrap_or(Value::Null));
            }
            json!(row)
        })
        .collect();
    let mut compact = json!({
        "at": snapshot_tag(snapshot),
        "cols": ["symbol", "path", "start", "end", "callers", "callees"],
        "rows": rows,
        "n": value.get("total"),
    });
    if value
        .get("coverage_gap_count")
        .and_then(Value::as_u64)
        .is_some_and(|gaps| gaps > 0)
    {
        compact["gaps"] = value["coverage_gap_count"].clone();
    }
    let truncated = value
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let offset = value
        .pointer("/page/offset")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if (truncated || offset > 0)
        && let Some(page) = value.get("page")
    {
        compact["page"] = page.clone();
    }
    if include_refs {
        compact["cols"]
            .as_array_mut()
            .expect("column array")
            .extend([json!("symbol_ref")]);
    }
    compact["cols"]
        .as_array_mut()
        .expect("column array")
        .push(json!("matched_by"));
    if include_signature {
        compact["cols"]
            .as_array_mut()
            .expect("column array")
            .push(json!("signature"));
    }
    if include_ast {
        compact["cols"]
            .as_array_mut()
            .expect("column array")
            .push(json!("ast_matches"));
        for field in ["algorithm", "language", "ast_scan"] {
            compact[field] = value.get(field).cloned().unwrap_or(Value::Null);
        }
    }
    insert_more_when_true(&mut compact, value.get("truncated"));
    pack_search_paths(&mut compact);
    compact
}

fn pack_search_paths(result: &mut Value) {
    let Some(column) = result["cols"]
        .as_array()
        .and_then(|columns| columns.iter().position(|col| col == "path"))
    else {
        return;
    };
    let Some(rows) = result.get("rows").and_then(Value::as_array) else {
        return;
    };
    if rows.len() < 2 {
        return;
    }
    let mut path_indices = std::collections::HashMap::<&str, usize>::new();
    let mut paths = Vec::<String>::new();
    let mut raw_bytes = 0_usize;
    let mut table_bytes = 12_usize; // ,"paths":[]
    for row in rows {
        if let Some(path) = row.get(column).and_then(Value::as_str) {
            raw_bytes += path.len() + 2;
            if !path_indices.contains_key(path) {
                let id = paths.len();
                path_indices.insert(path, id);
                paths.push(path.to_owned());
                table_bytes += path.len() + 3;
            }
            table_bytes += 2;
        }
    }
    if table_bytes >= raw_bytes {
        return;
    }
    if let Some(rows_mut) = result.get_mut("rows").and_then(Value::as_array_mut) {
        let mut owned_indices =
            std::collections::HashMap::<String, usize>::with_capacity(paths.len());
        for (id, path) in paths.iter().enumerate() {
            owned_indices.insert(path.clone(), id);
        }
        for row in rows_mut {
            if let Some(path) = row.get(column).and_then(Value::as_str)
                && let Some(&id) = owned_indices.get(path)
            {
                row[column] = json!(id);
            }
        }
    }
    result["cols"][column] = json!("path_id");
    result["paths"] = json!(paths);
}

fn compact_batch_items(value: &Value, compact_one: fn(&Value) -> Value) -> Option<Value> {
    let items = value.get("items")?.as_array()?;
    let compact_items: Vec<_> = items
        .iter()
        .map(|item| {
            if item.get("error").is_some() {
                item.clone()
            } else {
                let mut entry = compact_one(item);
                if let Some(obj) = entry.as_object_mut() {
                    obj.remove("at");
                }
                entry
            }
        })
        .collect();
    Some(json!({
        "at": snapshot_tag(value.get("snapshot")),
        "items": compact_items,
    }))
}

pub(super) fn compact_outline(value: &Value) -> Value {
    if let Some(batch) = compact_batch_items(value, compact_outline) {
        return batch;
    }
    let include_refs = value
        .get("symbols")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.pointer("/symbol_ref").is_some())
        });
    let rows: Vec<_> = value
        .get("symbols")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let mut row = vec![
                item.get("symbol").cloned().unwrap_or(Value::Null),
                item.pointer("/span/start").cloned().unwrap_or(Value::Null),
                item.pointer("/span/end").cloned().unwrap_or(Value::Null),
            ];
            if include_refs {
                row.push(item.get("symbol_ref").cloned().unwrap_or(Value::Null));
            }
            json!(row)
        })
        .collect();
    let mut compact = json!({
        "at":snapshot_tag(value.get("snapshot")),
        "path":value.get("path"),
        "language":value.get("language"),
        "cols":["symbol","start","end"],
        "rows":rows,
        "n":value.get("total"),
        "gaps":value.get("coverage_gap_count"),
    });
    if include_refs {
        compact["cols"]
            .as_array_mut()
            .expect("column array")
            .extend([json!("symbol_ref")]);
    }
    insert_more_when_true(&mut compact, value.get("truncated"));
    if let Some(imports) = value.get("imports").and_then(Value::as_array) {
        compact["import_cols"] = json!([
            "local",
            "symbol",
            "path",
            "start",
            "end",
            "site_start",
            "site_end",
            "resolver",
            "confidence"
        ]);
        compact["imports"] = json!(
            imports
                .iter()
                .map(|i| json!([
                    i.get("local"),
                    i.pointer("/target/symbol"),
                    i.pointer("/target/path"),
                    i.pointer("/target/span/start"),
                    i.pointer("/target/span/end"),
                    i.pointer("/evidence/span/start"),
                    i.pointer("/evidence/span/end"),
                    i.pointer("/evidence/resolver"),
                    i.pointer("/evidence/confidence")
                ]))
                .collect::<Vec<_>>()
        );
        compact["imports_n"] = value.get("total_imports").cloned().unwrap_or(Value::Null);
        if value.get("imports_truncated") == Some(&Value::Bool(true)) {
            compact["imports_more"] = json!(true);
        }
        if let Some(hash) = imports
            .first()
            .and_then(|i| i.pointer("/evidence/source_hash"))
        {
            compact["import_source_hash"] = hash.clone();
        }
    }
    compact
}

pub(super) fn compact_architecture(value: &Value) -> Value {
    let packages = value
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            json!([
                item.get("name"),
                item.get("files"),
                item.get("symbols"),
                item.get("fan_in"),
                item.get("fan_out")
            ])
        })
        .collect::<Vec<_>>();
    let boundaries = value
        .get("boundaries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let evidence = item
                .get("evidence")
                .and_then(Value::as_array)
                .and_then(|items| items.first());
            json!([
                item.get("source"),
                item.get("target"),
                item.get("edges"),
                item.get("relations"),
                item.get("confidence"),
                evidence.and_then(|row| row.get("path")),
                evidence.and_then(|row| row.pointer("/span/start")),
                evidence.and_then(|row| row.pointer("/span/end"))
            ])
        })
        .collect::<Vec<_>>();
    let hotspots = value
        .get("hotspots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| json!([item.get("symbol"), item.get("path"), item.get("fan_in")]))
        .collect::<Vec<_>>();
    let cycles = value
        .get("cycles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("packages"))
        .collect::<Vec<_>>();
    let communities = value
        .get("communities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            json!([
                item.get("packages"),
                item.get("internal_weight"),
                item.get("cut_weight"),
                item.get("cohesion")
            ])
        })
        .collect::<Vec<_>>();
    let symbol_communities = value
        .get("symbol_communities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(12)
        .map(|item| {
            let top_nodes = item
                .get("top_nodes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            let representative_path = top_nodes.first().and_then(|node| node.get("path"));
            let top_symbols = top_nodes
                .iter()
                .filter_map(|node| node.get("symbol"))
                .collect::<Vec<_>>();
            json!([
                item.get("label"),
                item.get("members"),
                item.get("cohesion"),
                item.get("packages"),
                item.get("edge_types"),
                representative_path,
                top_symbols
            ])
        })
        .collect::<Vec<_>>();
    let mut compact = json!({
        "at":snapshot_tag(value.get("snapshot")),
        "page":value.get("page"),
        "relation_kinds":value.get("relation_kinds"),
        "package_cols":["name","files","symbols","fan_in","fan_out"],
        "packages":packages,
        "boundary_cols":["source","target","edges","relations","confidence","path","start","end"],
        "boundaries":boundaries,
        "hotspot_cols":["symbol","path","fan_in"],
        "hotspots":hotspots,
        "cycles":cycles,
        "community_cols":["packages","internal_weight","cut_weight","cohesion"],
        "communities":communities,
        "community_detection":value.get("community_detection"),
        "symbol_community_cols":["label","members","cohesion","packages","edge_types","representative_path","top_symbols"],
        "symbol_communities":symbol_communities,
        "symbol_community_detection":value.get("symbol_community_detection"),
        "totals":value.get("totals"),
        "import_resolution":value.get("import_resolution"),
        "reference_resolution":value.get("reference_resolution"),
        "gaps":value.get("coverage_gap_count"),
        "partial":value.get("partial")
    });
    insert_more_when_true(&mut compact, value.get("truncated"));
    let encoded = serde_json::to_string(&compact).expect("compact architecture serializes");
    let payload_tokens = Tokenizer::o200k_base()
        .expect("bundled o200k tokenizer")
        .count(&encoded);
    compact
        .as_object_mut()
        .expect("compact architecture is an object")
        .insert("payload_tokens".to_owned(), json!(payload_tokens));
    compact
}

pub(super) fn compact_trace(value: &Value) -> Value {
    let include_refs = value
        .get("nodes")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.pointer("/symbol_ref").is_some())
        });
    let snapshot = value.get("snapshot");
    let include_evidence = value.get("evidence").is_some();
    let mut paths = Vec::<String>::new();
    let rows: Vec<_> = value
        .get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let path_id = item.get("path").and_then(Value::as_str).map(|path| {
                paths
                    .iter()
                    .position(|stored| stored == path)
                    .unwrap_or_else(|| {
                        paths.push(path.to_owned());
                        paths.len() - 1
                    })
            });
            let mut row = vec![
                item.get("symbol").cloned().unwrap_or(Value::Null),
                json!(path_id),
                item.get("hop").cloned().unwrap_or(Value::Null),
                item.get("direction").cloned().unwrap_or(Value::Null),
            ];
            if include_evidence {
                row.extend([
                    item.get("evidence").cloned().unwrap_or(Value::Null),
                    item.get("count").cloned().unwrap_or(Value::Null),
                ]);
            }
            if include_refs {
                row.push(item.get("symbol_ref").cloned().unwrap_or(Value::Null));
            }
            json!(row)
        })
        .collect();
    let mut compact = json!({
        "root": value.get("root").map(compact_trace_root),
        "at": snapshot_tag(snapshot),
        "paths":paths,
        "cols": ["symbol", "path_id", "hop", "direction"],
        "rows": rows,
        "n": value.get("total"),
        "gaps": value.get("coverage_gap_count"),
    });
    if include_evidence {
        compact["cols"] = json!(["symbol", "path_id", "hop", "direction", "evidence", "count"]);
        compact["evidence"] = value["evidence"].clone();
    }
    if include_refs {
        compact["cols"]
            .as_array_mut()
            .expect("column array")
            .extend([json!("symbol_ref")]);
    }
    insert_more_when_true(&mut compact, value.get("truncated"));
    compact
}

pub(super) fn compact_usages(value: &Value) -> Value {
    let include_refs = value
        .get("usages")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.pointer("/source/symbol_ref").is_some())
        });
    let include_evidence = value.get("evidence").is_some();
    let mut paths = Vec::<String>::new();
    let rows: Vec<_> = value
        .get("usages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let site_path = item.pointer("/site/path").and_then(Value::as_str);
            let path_id = site_path.map(|path| {
                paths
                    .iter()
                    .position(|stored| stored == path)
                    .unwrap_or_else(|| {
                        paths.push(path.to_owned());
                        paths.len() - 1
                    })
            });
            let mut row = vec![
                item.pointer("/source/symbol")
                    .cloned()
                    .unwrap_or(Value::Null),
                json!(path_id),
                item.get("hop").cloned().unwrap_or(Value::Null),
                item.pointer("/via/symbol").cloned().unwrap_or(Value::Null),
                item.get("relation").cloned().unwrap_or(Value::Null),
                item.pointer("/site/span/start")
                    .cloned()
                    .unwrap_or(Value::Null),
                item.pointer("/site/span/end")
                    .cloned()
                    .unwrap_or(Value::Null),
                item.get("resolver").cloned().unwrap_or(Value::Null),
            ];
            if include_evidence {
                row.extend([
                    item.get("evidence").cloned().unwrap_or(Value::Null),
                    item.get("count").cloned().unwrap_or(Value::Null),
                ]);
            }
            if include_refs {
                row.extend([
                    item.pointer("/source/symbol_ref")
                        .cloned()
                        .unwrap_or(Value::Null),
                    item.pointer("/via/symbol_ref")
                        .cloned()
                        .unwrap_or(Value::Null),
                ]);
            }
            json!(row)
        })
        .collect();
    let mut compact = json!({
        "at":snapshot_tag(value.get("snapshot")),
        "target":value.get("target").map(compact_trace_root),
        "paths":paths,
        "cols":["source","path_id","hop","via","relation","site_start","site_end","resolver"],
        "rows":rows,
        "n":value.get("total"),
        "gaps":value.get("coverage_gap_count")
    });
    if include_evidence {
        compact["cols"] = json!([
            "source",
            "path_id",
            "hop",
            "via",
            "relation",
            "site_start",
            "site_end",
            "resolver",
            "evidence",
            "count"
        ]);
        compact["evidence"] = value["evidence"].clone();
    }
    if include_refs {
        compact["cols"]
            .as_array_mut()
            .expect("column array")
            .extend([json!("source_ref"), json!("via_ref")]);
    }
    insert_more_when_true(&mut compact, value.get("truncated"));
    compact
}

pub(super) fn compact_refactors(value: &Value) -> Value {
    let mut paths = Vec::<String>::new();
    let rows = value
        .get("candidates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|candidate| {
            let left = compact_refactor_symbol(candidate.get("left"), &mut paths);
            let right = compact_refactor_symbol(candidate.get("right"), &mut paths);
            let shared = candidate
                .get("shared_callees")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|callee| callee.pointer("/target/symbol"))
                .collect::<Vec<_>>();
            let incoming = candidate.get("incoming_calls").and_then(Value::as_array);
            let callers = incoming
                .into_iter()
                .flatten()
                .take(4)
                .map(|call| compact_refactor_symbol(call.get("source"), &mut paths))
                .collect::<Vec<_>>();
            json!([
                left,
                right,
                candidate.get("language"),
                candidate.pointer("/similarity/total"),
                shared,
                candidate.get("id"),
                callers,
                incoming.map_or(0, Vec::len),
                candidate.get("quality_checks")
            ])
        })
        .collect::<Vec<_>>();
    let mut compact = json!({
        "at":snapshot_tag(value.get("snapshot")),
        "status":value.get("status"),
        "paths":paths,
        "cols":["left","right","language","score","shared_callees","candidate_id","callers","incoming_calls_count","quality_checks"],
        "rows":rows,
        "n":value.get("total"),
        "gaps":value.get("coverage_gap_count"),
        "partial":value.get("partial")
    });
    insert_more_when_true(&mut compact, value.get("truncated"));
    let encoded = serde_json::to_string(&compact).expect("compact refactor result serializes");
    let payload_tokens = Tokenizer::o200k_base()
        .expect("bundled o200k tokenizer")
        .count(&encoded);
    compact
        .as_object_mut()
        .expect("compact result is an object")
        .insert("payload_tokens".to_owned(), json!(payload_tokens));
    compact
}

pub(super) fn compact_refactor_symbol(value: Option<&Value>, paths: &mut Vec<String>) -> Value {
    let Some(value) = value else {
        return Value::Null;
    };
    let path_id = value.get("path").and_then(Value::as_str).map(|path| {
        paths
            .iter()
            .position(|stored| stored == path)
            .unwrap_or_else(|| {
                paths.push(path.to_owned());
                paths.len() - 1
            })
    });
    json!([value.get("symbol"), path_id])
}

pub(super) fn compact_status(value: &Value) -> Value {
    let snapshot = value.get("snapshot");
    let gaps: Vec<_> = value
        .get("coverage_gaps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(8)
        .cloned()
        .collect();
    let mut result = json!({
        "at": snapshot_tag(snapshot),
        "freshness": value.get("freshness"),
        "server": value.get("server"),
        "graph": value.get("graph"),
        "gaps_n": value.get("coverage_gap_count"),
    });
    if let Some(swift) = value.get("swift_compiler")
        && swift.get("enabled").and_then(Value::as_bool) == Some(true)
    {
        result["swift_compiler"] = swift.clone();
    }
    if let Some(changed) = value.get("changed_paths").and_then(Value::as_array)
        && !changed.is_empty()
    {
        result["changed"] = json!(changed);
    }
    if let Some(summary) = value.get("coverage_summary").and_then(Value::as_object) {
        let non_zero: serde_json::Map<String, Value> = summary
            .iter()
            .filter(|(_, count)| count.as_u64().is_none_or(|n| n > 0))
            .map(|(key, count)| (key.clone(), count.clone()))
            .collect();
        if !non_zero.is_empty() {
            result["gap_kinds"] = Value::Object(non_zero);
        }
    }
    if !gaps.is_empty() {
        result["gaps"] = json!(gaps);
    }
    insert_more_when_true(&mut result, value.get("coverage_gaps_truncated"));
    if let Some(timing) = value.get("refresh_timing") {
        result["refresh_timing"] = timing.clone();
    }
    result
}

pub(super) fn compact_uncertainty_counts(uncertainties: Option<&Value>) -> Value {
    let mut counts = serde_json::Map::new();
    for uncertainty in uncertainties
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(kind) = uncertainty.get("kind").and_then(Value::as_str) else {
            continue;
        };
        let count = counts.get(kind).and_then(Value::as_u64).unwrap_or(0) + 1;
        counts.insert(kind.to_owned(), json!(count));
    }
    Value::Object(counts)
}

pub(super) fn compact_snippet(value: &Value) -> Value {
    if let Some(batch) = compact_batch_items(value, compact_snippet) {
        return batch;
    }
    let mut compact = json!({
        "at":snapshot_tag(value.get("snapshot")),
        "symbol":value.get("symbol"),
        "path":value.get("path"),
        "definition_span":value.get("definition_span"),
        "body_span":value.get("body_span"),
        "source":value.get("source"),
    });
    if let Some(reference) = value.get("symbol_ref") {
        compact["symbol_ref"] = reference.clone();
    }
    if let Some(reference) = value.get("source_hash") {
        compact["source_hash"] = reference.clone();
    }
    compact
}

pub(super) fn compact_coverage(value: &Value) -> Value {
    let rows: Vec<_> = value
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| json!([item.get("path"), item.get("status"), item.get("gap_count")]))
        .collect();
    json!({
        "at":snapshot_tag(value.get("snapshot")),
        "cols":["path","status","gaps"],
        "rows":rows,
        "scopes":value.get("scopes"),
        "summary":value.get("summary"),
        "scope_summary":value.get("scope_summary"),
    })
}

pub(super) fn compact_framework_gates(value: &Value) -> Value {
    let frameworks = value
        .get("frameworks")
        .and_then(Value::as_object)
        .map(|object| {
            let mut map = serde_json::Map::new();
            for (key, framework) in object {
                map.insert(
                    key.clone(),
                    json!({
                        "confidence": framework.get("confidence"),
                        "verdict": framework.get("verdict"),
                        "positive_count": framework
                            .get("positive_matches")
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0),
                        "negative_count": framework
                            .get("negative_matches")
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0),
                    }),
                );
            }
            map
        });
    json!({
        "at": snapshot_tag(value.get("snapshot")),
        "algorithm": value.get("algorithm"),
        "llm_used": value.get("llm_used"),
        "verdict": value.get("verdict"),
        "would_block": value.get("would_block"),
        "fail_on": value.get("fail_on"),
        "rules": value.get("rules"),
        "partial": value.get("partial"),
        "totals": value.get("totals"),
        "frameworks": frameworks,
        "agent_handoff": value.get("agent_handoff"),
    })
}

pub(super) fn compact_security_gates(value: &Value) -> Value {
    let secret_count = value
        .get("secret_findings")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let dependency_count = value
        .get("dependency_findings")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let license_count = value
        .get("license_findings")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    json!({
        "at": snapshot_tag(value.get("snapshot")),
        "algorithm": value.get("algorithm"),
        "llm_used": value.get("llm_used"),
        "verdict": value.get("verdict"),
        "would_block": value.get("would_block"),
        "fail_on": value.get("fail_on"),
        "rules": value.get("rules"),
        "partial": value.get("partial"),
        "totals": value.get("totals"),
        "secret_findings_count": secret_count,
        "dependency_findings_count": dependency_count,
        "license_findings_count": license_count,
        "coverage_gap_count": value.get("coverage_gap_count"),
        "agent_handoff": value.get("agent_handoff"),
    })
}

pub(super) fn compact_record_row(value: &Value) -> Value {
    json!([
        value.get("path"),
        value
            .get("span_start")
            .or_else(|| value.pointer("/span/start")),
        value.get("span_end").or_else(|| value.pointer("/span/end")),
        value.get("text"),
        value.get("provenance"),
    ])
}

pub(super) fn snapshot_tag(snapshot: Option<&Value>) -> Option<String> {
    let snapshot = snapshot?;
    let revision: String = snapshot
        .get("repo_revision")?
        .as_str()?
        .chars()
        .take(12)
        .collect();
    let generation = snapshot.get("graph_generation")?.as_u64()?;
    Some(format!("{revision}@{generation}"))
}

pub(super) fn insert_more_when_true(value: &mut Value, more: Option<&Value>) {
    if more.and_then(Value::as_bool) == Some(true) {
        value
            .as_object_mut()
            .expect("compact result is an object")
            .insert("more".to_owned(), Value::Bool(true));
    }
}

pub(super) fn compact_trace_root(value: &Value) -> Value {
    let mut compact = json!({
        "symbol": value.get("symbol").or_else(|| value.get("qualified_name")),
        "path": value.get("path"),
        "span": [
            value.get("span_start").or_else(|| value.pointer("/span/start")),
            value.get("span_end").or_else(|| value.pointer("/span/end")),
        ],
    });
    if let Some(reference) = value.get("symbol_ref") {
        compact["symbol_ref"] = reference.clone();
    }
    compact
}

pub(super) fn compact_memory_record(value: &Value) -> Value {
    json!({
        "at": snapshot_tag(value.get("snapshot")),
        "id": value.pointer("/record/id"),
        "version": value.pointer("/record/version"),
        "memory_kind": value.pointer("/record/memory_kind"),
        "privacy_tag": value.pointer("/record/privacy_tag"),
        "source_hash": value.pointer("/record/source_hash"),
        "valid_until_unix_nanos": value.pointer("/record/valid_until_unix_nanos"),
        "code_link": value.pointer("/record/code_link"),
        "backend": value.get("backend"),
        "duplicate": value.get("duplicate"),
        "llm_used": false,
    })
}

fn memory_recall_tokens(value: &Value, tokenizer: &Tokenizer) -> serde_json::Result<u32> {
    Ok(tokenizer
        .count(&serde_json::to_string(value)?)
        .max(tokenizer.count(&serde_json::to_string(&compact_memory_recall(value))?)))
}

/// Preserve the largest ranked prefix of complete assertions before clipping code.
pub(super) fn bound_memory_recall(
    value: &mut Value,
    budget: u32,
    tokenizer: &Tokenizer,
) -> serde_json::Result<()> {
    if memory_recall_tokens(value, tokenizer)? <= budget {
        return Ok(());
    }
    let original_count = value["results"].as_array().expect("memory results").len();
    value["truncated"] = json!(true);
    let mut required = value.clone();
    for row in required["results"].as_array_mut().expect("memory results") {
        row.as_object_mut().expect("memory row").remove("code");
    }
    // An empty budget-limited response must not look like empty project memory.
    // Compute a usable budget for the first complete assertion, without optional code.
    let mut first = required.clone();
    first["results"]
        .as_array_mut()
        .expect("memory results")
        .truncate(1);
    first["budget_omitted"] = json!(original_count.saturating_sub(1));
    first["minimum_budget"] = json!(0);
    let mut minimum_budget = memory_recall_tokens(&first, tokenizer)?;
    loop {
        first["minimum_budget"] = json!(minimum_budget);
        let measured = memory_recall_tokens(&first, tokenizer)?;
        if measured <= minimum_budget {
            break;
        }
        minimum_budget = measured;
    }
    if memory_recall_tokens(&required, tokenizer)? > budget {
        // Determine the affordable rows without repeatedly tokenizing their source.
        let rows = required["results"]
            .as_array()
            .expect("memory results")
            .clone();
        let (mut low, mut high) = (0, rows.len());
        while low < high {
            let mid = (low + high).div_ceil(2);
            required["results"] = json!(&rows[..mid]);
            if memory_recall_tokens(&required, tokenizer)? <= budget {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        value["results"]
            .as_array_mut()
            .expect("memory results")
            .truncate(low);
    }
    note_budget_omissions(value, original_count, minimum_budget);
    while memory_recall_tokens(value, tokenizer)? > budget {
        let rows = value["results"].as_array_mut().expect("memory results");
        if rows.is_empty() {
            break;
        }
        if !rows.iter_mut().rev().any(trim_memory_code_context) {
            rows.pop();
            note_budget_omissions(value, original_count, minimum_budget);
        }
    }
    Ok(())
}

fn note_budget_omissions(value: &mut Value, original_count: usize, minimum_budget: u32) {
    let omitted = original_count - value["results"].as_array().expect("memory results").len();
    if omitted > 0 {
        value["budget_omitted"] = json!(omitted);
        value["minimum_budget"] = json!(minimum_budget);
    }
}

/// Reduce optional navigation context before dropping any memory assertion.
fn trim_memory_code_context(row: &mut Value) -> bool {
    let Some(code) = row.get_mut("code").and_then(Value::as_object_mut) else {
        return false;
    };
    if let Some(candidates) = code.get_mut("candidates").and_then(Value::as_array_mut)
        && !candidates.is_empty()
    {
        candidates.pop();
        code.insert("candidates_truncated".to_owned(), json!(true));
        code.insert("truncated".to_owned(), json!(true));
        return true;
    }
    if let Some(source) = code.get("source").and_then(Value::as_str) {
        let chars = source.chars().count();
        if chars > 64 {
            let end = source
                .char_indices()
                .nth(chars / 2)
                .expect("half of source")
                .0;
            // Keep complete lines when possible, and never split a UTF-8 character.
            let end = source[..end].rfind('\n').map_or(end, |i| i + 1);
            let prefix = source[..end].to_owned();
            if let Some(start) = code
                .get("span")
                .and_then(|span| span["start_line"].as_u64())
            {
                code.get_mut("span").expect("code span")["end_line"] =
                    json!(start + prefix.split_inclusive('\n').count() as u64 - 1);
            }
            code.insert("source".to_owned(), json!(prefix));
        } else {
            code.remove("source");
            code.remove("span");
            code.insert("status".to_owned(), json!("budget_omitted"));
        }
        code.insert("truncated".to_owned(), json!(true));
        return true;
    }
    row.as_object_mut().expect("memory row").remove("code");
    true
}

pub(super) fn compact_memory_recall(value: &Value) -> Value {
    const ALL_COLS: [&str; 21] = [
        "scope",
        "id",
        "version",
        "memory_kind",
        "confidence",
        "fact",
        "source_kind",
        "provenance",
        "source_ref",
        "freshness",
        "task_id",
        "event_id",
        "recorded_unix_nanos",
        "updated_unix_nanos",
        "valid_until_unix_nanos",
        "update_reason",
        "score",
        "code_link",
        "code",
        "privacy_tag",
        "source_hash",
    ];
    let items: Vec<&Value> = value
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(50)
        .collect();
    let any_distinct_recorded = items
        .iter()
        .any(|item| item.get("recorded_unix_nanos") != item.get("updated_unix_nanos"));
    let any_custom_privacy = items.iter().any(|item| {
        item.get("privacy_tag")
            .and_then(Value::as_str)
            .is_some_and(|tag| tag != "default")
    });
    let active_cols: Vec<&str> = if items.is_empty() {
        Vec::new()
    } else {
        ALL_COLS
            .into_iter()
            .filter(|col| {
                if *col == "recorded_unix_nanos" && !any_distinct_recorded {
                    return false;
                }
                if *col == "privacy_tag" && !any_custom_privacy {
                    return false;
                }
                items
                    .iter()
                    .any(|item| item.get(*col).is_some_and(|v| !v.is_null()))
            })
            .collect()
    };
    let rows: Vec<_> = items
        .iter()
        .map(|item| {
            Value::Array(
                active_cols
                    .iter()
                    .map(|col| {
                        compact_memory_cell(col, item.get(*col).cloned().unwrap_or(Value::Null))
                    })
                    .collect(),
            )
        })
        .collect();
    let mut compact = json!({
        "at": snapshot_tag(value.get("snapshot")),
        "rows": rows,
        "backend": value.get("backend"),
        "search_mode": value.get("search_mode"),
    });
    if !active_cols.is_empty() {
        compact["cols"] = json!(active_cols);
    }
    if let Some(model) = value.get("embedding_model")
        && !model.is_null()
    {
        compact["embedding_model"] = model.clone();
    }
    if value.get("truncated").and_then(Value::as_bool) == Some(true) {
        compact["truncated"] = json!(true);
    }
    for field in ["budget_omitted", "minimum_budget"] {
        if let Some(value) = value.get(field) {
            compact[field] = value.clone();
        }
    }
    compact
}

fn compact_memory_cell(col: &str, val: Value) -> Value {
    match col {
        "provenance" => {
            let Some(obj) = val.as_object() else {
                return val;
            };
            let mut slim = serde_json::Map::new();
            if let Some(path) = obj.get("path")
                && path.as_str().is_some_and(|s| !s.is_empty())
            {
                slim.insert("path".to_owned(), path.clone());
            }
            if let Some(span) = obj.get("span")
                && !span.is_null()
            {
                slim.insert("span".to_owned(), span.clone());
            }
            if slim.is_empty() {
                Value::Null
            } else {
                Value::Object(slim)
            }
        }
        "score" => val
            .as_f64()
            .map_or(val, |score| json!((score * 10_000.0).round() / 10_000.0)),
        "code_link" => match val.as_object() {
            Some(obj) => {
                let mut slim = obj.clone();
                slim.remove("source_hash");
                Value::Object(slim)
            }
            None => val,
        },
        _ => val,
    }
}

pub(super) fn compact_memory_batch(value: &Value) -> Value {
    json!({
        "at": snapshot_tag(value.get("snapshot")),
        "backend": value.get("backend"),
        "results": value.get("results"),
    })
}

pub(super) fn compact_memory_forget(value: &Value) -> Value {
    let mut compact = json!({
        "at": snapshot_tag(value.get("snapshot")),
        "id": value.get("id"),
        "forgotten": value.get("forgotten"),
        "backend": value.get("backend"),
    });
    if let Some(v) = value.get("tombstoned_versions") {
        compact["tombstoned_versions"] = v.clone();
    }
    compact
}

#[cfg(test)]
mod outline_import_tests {
    use super::*;

    #[test]
    fn model_visible_outline_preserves_python_import_identity_and_truncation() {
        let value = json!({"path":"pkg/main.py", "language":"python", "symbols":[],
            "total":0, "truncated":false, "coverage_gap_count":1,
            "total_imports":2, "imports_truncated":true,
            "imports":[{"local":"alias", "target":{"symbol":"helper","path":"pkg/helper.py",
                "span":{"start":4,"end":10}}, "evidence":{"span":{"start":20,"end":35},
                "source_hash":"source-hash", "resolver":"SYNTAX_EXACT", "confidence":"PROVEN"}}]});
        let result = model_visible_result("get_outline", &value);
        assert_eq!(
            result["imports"],
            json!([[
                "alias",
                "helper",
                "pkg/helper.py",
                4,
                10,
                20,
                35,
                "SYNTAX_EXACT",
                "PROVEN"
            ]])
        );
        assert_eq!(result["import_cols"].as_array().unwrap().len(), 9);
        assert_eq!(result["imports_n"], 2);
        assert_eq!(result["imports_more"], true);
        assert_eq!(result["import_source_hash"], "source-hash");
        assert_eq!(result["gaps"], 1);
        let mut ordinary = value;
        ordinary.as_object_mut().unwrap().remove("imports");
        assert!(compact_outline(&ordinary).get("import_cols").is_none());
    }
}
