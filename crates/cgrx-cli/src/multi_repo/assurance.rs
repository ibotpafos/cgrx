//! Optional evidence tools. Only the operator can select executable checks.
use super::{JsonRpcError, JsonRpcRequest, Router, Toolset, error};
use serde::Deserialize;
use serde_json::{Value, json};
mod verification;
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path},
    process::Command,
    time::Duration,
};

pub(super) const NAMES: &[&str] = &[
    "verify_change",
    "find_edge_cases",
    "verify_patch_independently",
    "mutation_check",
    "verify_intent",
    "predict_breakage",
    "self_healing",
    "run_task",
];
type Result<T> = std::result::Result<T, JsonRpcError>;
fn invalid(message: &str) -> JsonRpcError {
    error("cgrx.invalid_arguments", message)
}
pub(super) fn enabled(toolset: Toolset) -> bool {
    toolset == Toolset::Full && std::env::var("CGRX_QUALITY_TOOLS").as_deref() == Ok("1")
}

pub(super) fn schemas() -> Vec<Value> {
    let strings = json!({"type":"array","maxItems":16,"items":{"type":"string","minLength":1,"maxLength":256}});
    NAMES.iter().map(|name|{
        let mut props=json!({"path":{"type":"string"},"symbol":{"type":"string"},
            "run":{"type":"boolean","default":false,"description":"Execute trusted checks on temporary copies."}});
        let mut required=vec!["path","symbol"];
        let description=match *name{
            "verify_change"=>{
                required.clear();
                props["targets"]=json!({"type":"array","minItems":1,"maxItems":8,"uniqueItems":true,
                    "items":{"type":"object","additionalProperties":false,"required":["path","symbol"],
                    "properties":{"path":{"type":"string"},"symbol":{"type":"string"}}}});
                "Preview or verify one path/symbol or up to eight targets in one worktree. Repeat the same request to retry unresolved checks and refresh changed inputs."
            },
            "find_edge_cases"=> {
                props.as_object_mut().unwrap().remove("run");
                "Suggest boundary cases from a verified definition, with source locations."
            }
            "verify_patch_independently"=>"Compare HEAD and current sources using a separately configured independent test runner.",
            "mutation_check"=>"Preview or test up to four independent comparison mutations on temporary copies.",
            "verify_intent"=>{
                props["required"]=strings.clone();props["forbidden"]=strings.clone();
                "Check required and forbidden source literals in one definition. Provide at least one."
            }
            "predict_breakage"|"self_healing"|"run_task"=>{
                props["change"]=json!({"type":"object","additionalProperties":false,
                    "required":["kind","before","after","count"],"properties":{
                    "kind":{"enum":["string","number","identifier","call_expression"]},
                    "before":{"type":"string"},"after":{"type":"string"},"count":{"type":"integer","minimum":1,"maximum":64}}});
                if *name=="run_task" {
                    props["required"]=strings.clone();
                    props["forbidden"]=strings.clone();
                    props["remember"]=json!({"type":"boolean","default":false});
                    "Plan one target, check literal intent and test an AST change or one-line repair. Never apply. Optional verified memory."
                }else if *name=="predict_breakage" {
                    required.push("change");
                    "Preview an AST change, inspect consumers and optionally compare control and candidate tests."
                }else{
                    "Test an AST fix or restore one changed line from HEAD. Require failing control and passing repair. Never apply."
                }
            }
            _=>unreachable!(),
        };
        let mut schema=json!({"type":"object","additionalProperties":false,"properties":props,"required":required});
        if *name=="verify_change" {
            schema["oneOf"]=json!([{"required":["path","symbol"]},{"required":["targets"],"not":{"anyOf":[{"required":["path"]},{"required":["symbol"]}]}}]);
        }
        json!({"name":name,"description":description,"inputSchema":schema,"outputSchema":{"type":"object"},
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":true}})
    }).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    repo: String,
    path: String,
    symbol: String,
    #[serde(default)]
    run: bool,
    #[serde(default)]
    remember: bool,
    #[serde(default)]
    required: Vec<String>,
    #[serde(default)]
    forbidden: Vec<String>,
    change: Option<Change>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    kind: String,
    before: String,
    after: String,
    count: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    repo: String,
    #[serde(default)]
    run: bool,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    path: String,
    symbol: String,
}

fn batch(v: &Value) -> Result<Batch> {
    let batch: Batch =
        serde_json::from_value(v.clone()).map_err(|_| invalid("invalid verification batch"))?;
    let mut seen = std::collections::BTreeSet::new();
    if !Path::new(&batch.repo).is_absolute()
        || !(1..=8).contains(&batch.targets.len())
        || batch.targets.iter().any(|target| {
            !relative(&target.path)
                || target.symbol.trim().is_empty()
                || target.symbol.len() > 256
                || !seen.insert((&target.path, &target.symbol))
        })
    {
        return Err(invalid("expected 1..8 unique targets within one worktree"));
    }
    Ok(batch)
}

fn relative(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 1024
        && !p.contains(['\\', '\0'])
        && Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
fn parse(v: &Value) -> Result<Input> {
    serde_json::from_value(v.clone()).map_err(|_| invalid("invalid quality arguments"))
}
pub(super) fn validate(name: &str, v: &Value) -> Result<()> {
    if v.to_string().len() > 32768 {
        return Err(invalid("quality input too large"));
    }
    if name == "verify_change" && v.get("targets").is_some() {
        return batch(v).map(|_| ());
    }
    let q = parse(v)?;
    let n = q.required.len() + q.forbidden.len();
    let intent = matches!(name, "verify_intent" | "run_task");
    if !Path::new(&q.repo).is_absolute()
        || !relative(&q.path)
        || q.symbol.trim().is_empty()
        || q.symbol.len() > 256
        || intent != (n > 0)
        || (name != "run_task" && v.get("remember").is_some())
        || (q.remember && (!q.run || std::env::var("CGRX_QUALITY_MEMORY").as_deref() != Ok("1")))
        || n > 16
        || (!intent && (v.get("required").is_some() || v.get("forbidden").is_some()))
        || q.required
            .iter()
            .chain(&q.forbidden)
            .any(|s| s.trim().is_empty() || s.len() > 256)
        || (name == "predict_breakage" && q.change.is_none())
        || (!matches!(name, "run_task" | "predict_breakage" | "self_healing")
            && v.get("change").is_some())
        || (name == "find_edge_cases" && v.get("run").is_some())
    {
        return Err(invalid(
            "provide an absolute root, exact target and tool-specific criteria",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    files: Vec<String>,
    argv: Vec<String>,
    timeout_seconds: Option<u64>,
    cache_revision: Option<String>,
    #[serde(default)]
    cache_dependencies: Vec<String>,
}

fn read(root: &Path, file: &str) -> Result<String> {
    let path = root.join(file);
    if !relative(file)
        || path.canonicalize().ok().as_ref() != Some(&path)
        || !path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 2_097_152)
    {
        return Err(invalid("expected a regular in-root file up to 2 MiB"));
    }
    fs::read_to_string(path).map_err(|_| invalid("cannot read check input"))
}
fn configured(root: &Path, file: &str) -> Result<Check> {
    configured_from(root, file, "CGRX_QUALITY_CHECKS")
}

fn configured_from(root: &Path, file: &str, variable: &str) -> Result<Check> {
    let bad = || invalid("run requires a trusted check for this exact worktree and file");
    let config = std::env::var(variable).map_err(|_| bad())?;
    let mut checks: BTreeMap<String, BTreeMap<String, Check>> =
        serde_json::from_str(&config).map_err(|_| bad())?;
    let check = checks
        .get_mut(root.to_str().ok_or_else(bad)?)
        .and_then(|m| m.remove(file))
        .ok_or_else(bad)?;
    if check.files.len() > 32
        || check.cache_dependencies.len() > 32
        || check
            .cache_dependencies
            .iter()
            .any(|path| !Path::new(path).is_absolute())
        || check
            .cache_revision
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 256)
        || !check.files.iter().any(|f| f == file)
        || !check
            .argv
            .first()
            .is_some_and(|p| Path::new(p).is_absolute() && Path::new(p).is_file())
        || !(1..=120).contains(&check.timeout_seconds.unwrap_or(30))
    {
        return Err(bad());
    }
    Ok(check)
}

fn check_copy(check: &Check, files: &BTreeMap<String, String>) -> Result<Value> {
    let fail = || {
        error(
            "cgrx.quality_check_failed",
            "unable to stage or start trusted check",
        )
    };
    let dir = tempfile::tempdir().map_err(|_| fail())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).map_err(|_| fail())?;
    }
    for (name, data) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).map_err(|_| fail())?;
        fs::write(path, data).map_err(|_| fail())?;
    }
    crate::mcp_backend::isolated_check(
        dir.path(),
        &check.argv,
        Duration::from_secs(check.timeout_seconds.unwrap_or(30)),
    )
    .map_err(|_| fail())
}

fn digest(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

fn repair(root: &Path, path: &str, src: &str, range: std::ops::Range<usize>) -> Option<Value> {
    let blob = format!("HEAD:{path}");
    let git = |action: &str| {
        let o = Command::new(cgrx_cli::git_executable())
            .current_dir(root)
            .args(["cat-file", action, &blob])
            .output()
            .ok()?;
        o.status.success().then_some(o.stdout)
    };
    if std::str::from_utf8(&git("-s")?)
        .ok()?
        .trim()
        .parse::<usize>()
        .ok()?
        > 2_097_152
    {
        return None;
    }
    let head = String::from_utf8(git("blob")?).ok()?;
    let mut lines = head.split_inclusive('\n');
    let mut patch = None;
    let mut start = 0;
    for line in src.split_inclusive('\n') {
        let original = lines.next()?;
        let end = start + line.len();
        if line != original {
            // The syntax span can exclude the export prefix, whitespace or trailing comment.
            // Refuse boundary insertions too (for example a removed export).
            let left = if range.start >= start {
                range.start - start + 1
            } else {
                0
            };
            let right = end.saturating_sub(range.end);
            if patch.is_some()
                || left + right >= line.len()
                || left + right >= original.len()
                || line.get(..left)? != original.get(..left)?
                || line.get(line.len() - right..)? != original.get(original.len() - right..)?
                || original.len() > 4096
                || line.trim().is_empty()
            {
                return None;
            }
            patch = Some(json!({"start":start,"end":end,"after":original}));
        }
        start = end;
    }
    if lines.next().is_some() { None } else { patch }
}

fn criteria(q: &Input, body: &str) -> Vec<bool> {
    q.required
        .iter()
        .map(|s| body.contains(s))
        .chain(q.forbidden.iter().map(|s| !body.contains(s)))
        .collect()
}

fn evidence(packet: &Value, index: usize) -> Value {
    let lane = |k: &str| {
        packet[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["definition"] == index)
            .map(|r| json!({"path":r["path"],"symbol":r["symbol"]}))
            .collect::<Vec<_>>()
    };
    let consumers = lane("callers");
    json!({"exposure":if consumers.is_empty(){"unknown"}else{"known_consumers"},
           "partial":packet["truncated"]==true || consumers.is_empty(),
           "consumers":consumers,"unverified_references":lane("reference_hints"),
           "tests":([lane("tests"),lane("test_hints")].concat())})
}

fn discard_patch(report: &mut Value) {
    for field in [
        "patch",
        "replacements",
        "candidate_blake3",
        "basis",
        "candidate_criteria",
    ] {
        report.as_object_mut().unwrap().remove(field);
    }
}

impl Router {
    pub(super) fn assess(
        &mut self,
        req: JsonRpcRequest,
        repo_id: &mut Option<String>,
        cache: &mut &'static str,
    ) -> Result<Value> {
        let name = req.params["name"].as_str().unwrap();
        if name == "verify_change" && req.params["arguments"].get("targets").is_some() {
            let batch = batch(&req.params["arguments"])?;
            let root = Path::new(&batch.repo)
                .canonicalize()
                .map_err(|_| invalid("missing worktree"))?;
            let snapshot = verification::batch_snapshot(&root, &batch)?;
            let mut rows = Vec::new();
            for target in &batch.targets {
                let args =
                    json!({"repo":root,"path":target.path,"symbol":target.symbol,"run":batch.run});
                let request = JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: req.id.clone(),
                    params: json!({"name":name,"arguments":args}),
                    method: "tools/call".into(),
                };
                let row = match self.assess(request, repo_id, cache) {
                    Ok(mut result) => result["result"]["structuredContent"].take(),
                    Err(e) => {
                        json!({"path":target.path,"symbol":target.symbol,"status":"error","error":e.message})
                    }
                };
                rows.push(row);
            }
            if verification::batch_snapshot(&root, &batch)? != snapshot {
                return Err(invalid("verification batch changed during execution"));
            }
            let expected = if batch.run { "verified" } else { "preview" };
            let status = if rows.iter().all(|row| row["status"] == expected) {
                expected
            } else {
                "incomplete"
            };
            let report = json!({"status":status,"results":rows,"applied":false});
            return Ok(
                json!({"jsonrpc":"2.0","id":req.id,"result":{"content":[{"type":"text","text":report.to_string()}],"structuredContent":report}}),
            );
        }
        let q = parse(&req.params["arguments"])?;
        let root = Path::new(&q.repo)
            .canonicalize()
            .map_err(|_| invalid("missing worktree"))?;
        let mut invoke = |mut args: Value| -> Result<Value> {
            args["repo"] = json!(root);
            args["task"] = json!(q.symbol);
            args["include_memory"] = json!(false);
            args["budget"] = json!(8000);
            let mut r = self.call(
                JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(1)),
                    method: "tools/call".into(),
                    params: json!({"name":"prepare_edit_bundle","arguments":args}),
                },
                repo_id,
                cache,
                true,
            )?;
            r.pointer_mut("/result/structuredContent")
                .map(Value::take)
                .ok_or_else(|| invalid("missing or rejected graph evidence"))
        };
        let packet = invoke(json!({}))?;
        let defs: Vec<_> = packet["definitions"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, r)| r["path"] == q.path && r["symbol"] == q.symbol)
            .collect();
        let [(idx, def)] = defs.as_slice() else {
            return Err(invalid("expected one exact definition"));
        };
        let src = read(&root, &q.path)?;
        let hash = digest(&src);
        let start = def["start"]
            .as_u64()
            .ok_or_else(|| invalid("missing start"))? as usize;
        let end = def["end"].as_u64().ok_or_else(|| invalid("missing end"))? as usize;
        let body = src
            .get(start..end)
            .ok_or_else(|| invalid("invalid source range"))?;
        if def["verified"] != true
            || def["partial"] == true
            || def["file_blake3"] != hash
            || def["source"] != body
        {
            return Err(invalid("partial or stale definition"));
        }
        let mut report = json!({"path":q.path,"symbol":q.symbol,"file_blake3":hash,"executed":false,"applied":false});
        let mut candidate = None;
        let mut matched = false;
        let cycle = name == "run_task";
        if cycle || name == "verify_intent" {
            let outcomes = criteria(&q, body);
            matched = outcomes.iter().all(|v| *v);
            report["criteria"] = json!(outcomes);
            report["status"] = json!(if matched { "matched" } else { "failed" });
        }
        if cycle {
            let risk = evidence(&packet, *idx);
            report["partial"] = risk["partial"].clone();
            report["plan"] = json!({"line":def["line"],"action":if q.change.is_some(){"test_change"}else{"check_or_repair"},
                "consumers":risk["consumers"].as_array().unwrap().len(),
                "unverified":risk["unverified_references"].as_array().unwrap().len(),
                "tests":risk["tests"],"exposure":risk["exposure"]});
        }
        if matches!(
            name,
            "find_edge_cases" | "verify_patch_independently" | "mutation_check" | "verify_change"
        ) {
            verification::evaluate(name, &q, &root, &src, start..end, &mut report)?;
        } else if let Some(change) = &q.change {
            let plan = invoke(
                json!({"edits":[{"path":q.path,"symbol":q.symbol,"file_blake3":hash,
                "kind":change.kind,"before":change.before,"after":change.after,"count":change.count}]}),
            )?;
            let mut next = src.clone();
            for row in plan["replacements"]
                .as_array()
                .ok_or_else(|| invalid("missing edit ranges"))?
            {
                next.replace_range(
                    row["start"].as_u64().unwrap() as usize..row["end"].as_u64().unwrap() as usize,
                    &change.after,
                );
            }
            if plan["files"][&q.path]["after"] != digest(&next) {
                return Err(invalid("candidate digest mismatch"));
            }
            if !cycle {
                report
                    .as_object_mut()
                    .unwrap()
                    .extend(evidence(&packet, *idx).as_object().unwrap().clone());
                report["status"] = json!("review_required");
            }
            if cycle || name == "self_healing" {
                report["basis"] = json!("ast");
                report["replacements"] = plan["replacements"].clone();
                report["status"] = json!("proposed");
            }
            candidate = Some(next);
        } else if name != "verify_intent"
            && (!cycle || !matched || q.run)
            && let Some(patch) = repair(&root, &q.path, &src, start..end)
        {
            let mut next = src.clone();
            next.replace_range(
                patch["start"].as_u64().unwrap() as usize..patch["end"].as_u64().unwrap() as usize,
                patch["after"].as_str().unwrap(),
            );
            report["patch"] = patch;
            report["basis"] = json!("single_line_HEAD");
            report["status"] = json!("proposed");
            candidate = Some(next);
        } else if name == "self_healing" {
            report["status"] = json!("no_candidate");
        }
        let mut candidate_matches = false;
        if let Some(next) = &candidate {
            report["candidate_blake3"] = json!(digest(next));
            if cycle {
                let changed_end = next
                    .len()
                    .checked_sub(src.len() - end)
                    .ok_or_else(|| invalid("invalid candidate range"))?;
                let outcomes = criteria(
                    &q,
                    next.get(start..changed_end)
                        .ok_or_else(|| invalid("invalid candidate scope"))?,
                );
                candidate_matches = outcomes.iter().all(|v| *v);
                report["candidate_criteria"] = json!(outcomes);
                if !candidate_matches {
                    report["status"] = json!("intent_failed");
                }
            }
        }
        if q.run && (cycle || candidate.is_some() || name == "verify_intent") {
            let check = configured(&root, &q.path)?;
            let mut files = BTreeMap::new();
            for file in &check.files {
                files.insert(file.clone(), read(&root, file)?);
            }
            if files[&q.path] != src {
                return Err(invalid("source changed before verification"));
            }
            let control = check_copy(&check, &files)?;
            let mut verdict = match control["status"].as_str() {
                Some("passed") if matched => "verified",
                Some("passed" | "failed") if cycle || name == "verify_intent" => "failed",
                _ => "inconclusive",
            };
            if cycle && q.change.is_none() && control["status"] == "passed" {
                discard_patch(&mut report);
            } else if let Some(next) = candidate {
                let healing = name == "self_healing";
                let expected = if healing { "failed" } else { "passed" };
                if control["status"] == expected || (cycle && control["status"] == "failed") {
                    files.insert(q.path.clone(), next);
                    let probe = check_copy(&check, &files)?;
                    files.insert(q.path.clone(), src);
                    verdict = match (healing, probe["status"].as_str()) {
                        (_, Some("passed")) if cycle && !candidate_matches => "intent_failed",
                        (_, Some("passed")) if cycle => "verified_candidate",
                        (_, Some("failed")) if cycle && control["status"] == "failed" => {
                            "unverified"
                        }
                        (true, Some("passed")) => "verified_candidate",
                        (true, _) => "unverified",
                        (false, Some("failed")) => "regression",
                        (false, Some("passed")) => "checks_passed",
                        _ => "inconclusive",
                    };
                    report["candidate"] = probe;
                } else if control["status"] == "failed" {
                    verdict = "baseline_failed";
                } else if control["status"] == "passed" {
                    verdict = "not_reproduced";
                }
            }
            for (file, data) in &files {
                if read(&root, file)? != *data {
                    return Err(invalid("check inputs changed during verification"));
                }
            }
            report["executed"] = json!(true);
            report["control"] = control;
            report["status"] = json!(verdict);
        }
        if cycle {
            let verified = matches!(
                report["status"].as_str(),
                Some("verified" | "verified_candidate")
            );
            if !verified && (q.run || !candidate_matches) {
                report.as_object_mut().unwrap().remove("patch");
                report.as_object_mut().unwrap().remove("replacements");
            }
            report["memory"] = if q.remember && verified {
                let outcome = report["status"].as_str().unwrap();
                let fingerprint = report["candidate_blake3"].as_str().unwrap_or(&hash);
                let fact = format!(
                    "run_task {outcome} for {} at {}. Checked file digest {fingerprint}. No patch applied.",
                    q.symbol, q.path
                );
                let request = JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(1)),
                    method: "tools/call".into(),
                    params: json!({"name":"memory_record","arguments":{"repo":root,"fact":fact,"source_kind":"tool",
                        "source_ref":format!("run_task:{fingerprint}"),"confidence":950}}),
                };
                match self.call(request, repo_id, cache, false) {
                    Ok(r) if r["result"]["structuredContent"].is_object() => {
                        let data = &r["result"]["structuredContent"];
                        json!({"status":"recorded","id":data.get("id").unwrap_or(&data["record"]["id"]),"duplicate":data["duplicate"]})
                    }
                    Ok(r) => json!({"status":"unconfirmed","error":r["error"]["data"]}),
                    Err(e) => json!({"status":"unconfirmed","error":e.data}),
                }
            } else {
                json!({"status":"skipped"})
            };
        }
        let text = report.to_string();
        Ok(
            json!({"jsonrpc":"2.0","id":req.id,"result":{"content":[{"type":"text","text":text}],"structuredContent":report}}),
        )
    }
}
