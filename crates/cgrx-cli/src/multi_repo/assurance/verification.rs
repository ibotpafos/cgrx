use super::{Check, Input, Result, check_copy, configured, configured_from, invalid, read};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::process::Command;

fn baseline(root: &Path, revision: &str, path: &str) -> Result<String> {
    let blob = format!("{revision}:{path}");
    let fetch = |kind: &str| {
        let output = Command::new(cgrx_cli::git_executable())
            .current_dir(root)
            .args(["cat-file", kind, &blob])
            .output()
            .map_err(|_| invalid("cannot read independent control"))?;
        if !output.status.success() {
            return Err(invalid("control input missing at HEAD"));
        }
        String::from_utf8(output.stdout).map_err(|_| invalid("control must be UTF-8"))
    };
    if !fetch("-s")?
        .trim()
        .parse::<usize>()
        .is_ok_and(|n| n <= 2_097_152)
    {
        return Err(invalid("control input exceeds 2 MiB"));
    }
    fetch("blob")
}

fn head(root: &Path) -> Result<String> {
    let output = Command::new(cgrx_cli::git_executable())
        .current_dir(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map_err(|_| invalid("missing control revision"))?;
    if !output.status.success() {
        return Err(invalid("missing control revision"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn outcome(result: &Value) -> &'static str {
    match result["status"].as_str() {
        Some("passed") => "passed",
        Some("failed") if result["exit_code"] == 1 => "failed",
        _ => "inconclusive",
    }
}

// Only successful deterministic checks may be reused. The operator owns the
// revision of ambient dependencies that cannot be discovered from argv.
type Files = BTreeMap<String, String>;
type Cache = std::collections::VecDeque<(blake3::Hash, Value)>;
static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(Cache::new());

fn cache_key(
    root: &Path,
    revision: &str,
    check: &Check,
    files: &Files,
    lane: &str,
    q: &Input,
    depth: usize,
) -> Result<Option<blake3::Hash>> {
    let Some(tag) = &check.cache_revision else {
        return Ok(None);
    };
    let mut hash = blake3::Hasher::new();
    hash.update(
        &serde_json::to_vec(&(
            root,
            revision,
            tag,
            lane,
            &q.path,
            &q.symbol,
            depth,
            &check.argv,
            check.timeout_seconds,
            &check.cache_dependencies,
            files,
        ))
        .map_err(|_| invalid("invalid cache inputs"))?,
    );
    for path in check
        .argv
        .iter()
        .filter(|p| Path::new(p).is_absolute())
        .chain(&check.cache_dependencies)
    {
        let path = Path::new(path);
        if !path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024 * 1024)
        {
            return Ok(None);
        }
        let bytes =
            std::fs::read(path).map_err(|_| invalid("cannot fingerprint check dependency"))?;
        hash.update(blake3::hash(&bytes).as_bytes());
    }
    Ok(Some(hash.finalize()))
}

pub(super) fn batch_snapshot(root: &Path, batch: &super::Batch) -> Result<blake3::Hash> {
    let mut files = std::collections::BTreeSet::new();
    for target in &batch.targets {
        files.insert(target.path.clone());
        if batch.run {
            for source in ["CGRX_QUALITY_CHECKS", "CGRX_INDEPENDENT_CHECKS"] {
                if let Ok(check) = configured_from(root, &target.path, source) {
                    files.extend(check.files);
                }
            }
        }
    }
    let mut hash = blake3::Hasher::new();
    if batch.run {
        hash.update(head(root)?.as_bytes());
    }
    for file in files {
        match read(root, &file) {
            Ok(data) => hash.update(blake3::hash(data.as_bytes()).as_bytes()),
            Err(_) => hash.update(&[0; 32]),
        };
    }
    Ok(hash.finalize())
}

fn cached(
    key: Option<blake3::Hash>,
    run: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<(Value, bool)> {
    if let Some(key) = key
        && let Ok(cache) = CACHE.lock()
        && let Some((_, report)) = cache.iter().find(|row| row.0 == key)
    {
        if report["status"] == "survivors" {
            let mut retry = json!({"previous":report["mutants"]});
            drop(cache);
            run(&mut retry)?;
            return Ok((retry, false));
        }
        return Ok((report.clone(), true));
    }
    let mut result = json!({});
    run(&mut result)?;
    Ok((result, false))
}

fn combined(
    q: &Input,
    root: &Path,
    src: &str,
    sites: &[(usize, usize, &'static str)],
    report: &mut Value,
) -> Result<()> {
    let mut cases = report["cases"].take().as_array().unwrap().clone();
    cases.retain(|case| case["kind"] != "comparison");
    let depth = if cases.iter().any(|case| {
        matches!(
            case["kind"].as_str(),
            Some("lock_scope" | "generation" | "numeric_coercion" | "aliasing")
        )
    }) || sites.len() >= 4
    {
        4
    } else if !cases.is_empty() || sites.len() > 1 {
        2
    } else {
        1
    };
    report["depth"] = json!(depth);
    report["truncated"] = json!(sites.len() > depth);
    report["planned"] = json!(sites.len().min(depth));
    if !q.run {
        report["status"] = json!("preview");
        if cases.is_empty() && !sites.is_empty() {
            cases.push(json!({"kind":"comparison","check":"Test equality and values on both sides of the comparison."}));
        }
        report["cases"] = json!(cases);
        return Ok(());
    }
    report.as_object_mut().unwrap().remove("cases");
    let revision = head(root)?;
    let independent = configured_from(root, &q.path, "CGRX_INDEPENDENT_CHECKS")?;
    let local = configured(root, &q.path)?;
    let inputs = |check: &Check| -> Result<Files> {
        let files = check
            .files
            .iter()
            .map(|file| Ok((file.clone(), read(root, file)?)))
            .collect::<Result<Files>>()?;
        if files[&q.path] != src {
            return Err(invalid("stale target"));
        }
        Ok(files)
    };
    let independent_files = inputs(&independent)?;
    let local_files = inputs(&local)?;
    let keys = || -> Result<_> {
        Ok([
            cache_key(
                root,
                &revision,
                &independent,
                &independent_files,
                "independent",
                q,
                depth,
            )?,
            cache_key(root, &revision, &local, &local_files, "mutation", q, depth)?,
        ])
    };
    let fingerprints = keys()?;
    let mutants: Vec<_> = sites
        .iter()
        .take(depth)
        .map(|&(start, end, replacement)| {
            json!({
                "start":start,"end":end,"before":&src[start..end],"after":replacement
            })
        })
        .collect();
    let (a, b) = std::thread::scope(|scope| -> Result<_> {
        let job = scope.spawn(|| {
            cached(fingerprints[0], |r| {
                verify(root, &independent_files, &independent, r)
            })
        });
        let mutation = cached(fingerprints[1], |r| {
            mutation_suite(&local, &local_files, &q.path, src, &mutants, r, 2)
        });
        let oracle = job
            .join()
            .map_err(|_| invalid("independent worker failed"))??;
        Ok((oracle, mutation?))
    })?;
    if head(root)? != revision
        || inputs(&independent)? != independent_files
        || inputs(&local)? != local_files
        || keys()? != fingerprints
    {
        return Err(invalid("check inputs changed during verification"));
    }
    let mut hits = Vec::new();
    for ((lane, (result, hit)), key) in [("independent", &a), ("mutation", &b)]
        .into_iter()
        .zip(fingerprints)
    {
        if *hit {
            hits.push(lane);
        } else if let Some(key) = key
            && matches!(
                result["status"].as_str(),
                Some("verified" | "all_killed" | "survivors")
            )
            && let Ok(mut cache) = CACHE.lock()
        {
            cache.retain(|(old, _)| *old != key);
            if cache.len() >= 128 {
                cache.pop_front();
            }
            cache.push_back((key, result.clone()));
        }
    }
    let mut issues = Vec::new();
    let mut killed = 0;
    for mutant in b.0["mutants"].as_array().into_iter().flatten() {
        if mutant["status"] == "killed" {
            killed += 1;
        } else {
            issues.push(json!({"start":mutant["start"],"before":mutant["before"],"after":mutant["after"],"status":mutant["status"]}));
        }
    }
    let oracle = &a.0["status"];
    let mutation = &b.0["status"];
    report["cached"] = json!(hits);
    report["executed"] = json!(a.0["executed"] == true && !a.1 || b.0["executed"] == true && !b.1);
    report["independent"] = oracle.clone();
    report["mutation"] = if sites.is_empty() && mutation == "all_killed" {
        json!("no_mutants")
    } else {
        mutation.clone()
    };
    report["killed"] = json!(killed);
    let reused = if b.1 {
        mutants.len()
    } else {
        b.0["reused"].as_u64().unwrap_or(0) as usize
    };
    report["reused_mutants"] = json!(reused);
    report["tested_mutants"] = json!(
        b.0["mutants"]
            .as_array()
            .map_or(0, Vec::len)
            .saturating_sub(reused)
    );
    report["status"] = if oracle != "verified" {
        oracle.clone()
    } else if mutation != "all_killed" {
        mutation.clone()
    } else {
        json!("verified")
    };
    if !issues.is_empty() {
        report["issues"] = json!(issues);
    }
    if oracle != "verified" {
        report["cases"] = json!(cases);
    }
    Ok(())
}

fn verify(
    root: &Path,
    files: &BTreeMap<String, String>,
    check: &Check,
    report: &mut Value,
) -> Result<()> {
    let revision = head(root)?;
    let control_files = files
        .keys()
        .map(|file| Ok((file.clone(), baseline(root, &revision, file)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    if &control_files == files {
        report["status"] = json!("no_change");
        return Ok(());
    }
    let control = check_copy(check, &control_files)?;
    let candidate = check_copy(check, files)?;
    if head(root)? != revision {
        return Err(invalid("HEAD changed during independent verification"));
    }
    report["status"] = json!(match (outcome(&control), outcome(&candidate)) {
        ("failed", "passed") => "verified",
        ("passed", "passed") => "not_reproduced",
        ("passed", "failed") => "regression",
        ("failed", "failed") => "still_failing",
        _ => "inconclusive",
    });
    report["revision"] = json!(revision);
    report["control"] = control;
    report["candidate"] = candidate;
    report["executed"] = json!(true);
    Ok(())
}

pub(super) fn evaluate(
    name: &str,
    q: &Input,
    root: &Path,
    src: &str,
    range: Range<usize>,
    report: &mut Value,
) -> Result<()> {
    let independent = name == "verify_patch_independently";
    let mut mutants = Vec::new();
    if !independent {
        let body = &src[range.clone()];
        let sites = cgrx_languages::comparison_sites(Path::new(&q.path), src, range.clone())
            .ok_or_else(|| invalid("comparison analysis requires a clean syntax tree"))?;
        if matches!(name, "find_edge_cases" | "verify_change") {
            let mut cases = Vec::new();
            for (pattern, kind, hint) in [
                (
                    "Number(",
                    "numeric_coercion",
                    "Check noncanonical numeric strings (01, 1.0, whitespace, exponents), non-finite values and round trips.",
                ),
                (
                    ".length",
                    "cardinality",
                    "Check empty, singleton, missing, duplicated and reordered items.",
                ),
                (
                    "undefined",
                    "absence",
                    "Distinguish omitted, null, empty and stale values.",
                ),
                (
                    ".Lock()",
                    "lock_scope",
                    "Pause an external callback and check unrelated operations can finish before it resumes.",
                ),
                (
                    "version",
                    "generation",
                    "Invalidate during a pending operation and verify stale data cannot be published.",
                ),
                (
                    "clone(",
                    "aliasing",
                    "Mutate input and returned copies independently, including cached and stale reads.",
                ),
                (
                    ".Before(",
                    "time_boundary",
                    "Check just before, exactly at and just after the deadline.",
                ),
            ] {
                if let Some(offset) = body.find(pattern) {
                    cases.push(json!({"kind":kind,"start":range.start+offset,"check":hint}));
                }
            }
            for &(start, end, _) in sites.iter().take(6) {
                cases.push(json!({"kind":"comparison","start":start,"operator":&src[start..end],
                                  "check":"Exercise equality and values on either side, including distinct operands."}));
            }
            report["truncated"] = json!(sites.len() > 6);
            report["status"] = json!(if cases.is_empty() {
                "no_hints"
            } else {
                "suggestions"
            });
            report["cases"] = json!(cases);
            if name == "verify_change" {
                return combined(q, root, src, &sites, report);
            }
            return Ok(());
        }
        report["truncated"] = json!(sites.len() > 4);
        for (start, end, replacement) in sites.into_iter().take(4) {
            mutants.push(
                json!({"start":start,"end":end,"before":&src[start..end],"after":replacement}),
            );
        }
        report["mutants"] = json!(mutants);
        if mutants.is_empty() {
            report["status"] = json!("no_mutants");
            return Ok(());
        }
    }
    report["status"] = json!("preview");
    if !q.run {
        return Ok(());
    }
    let check = if independent {
        configured_from(root, &q.path, "CGRX_INDEPENDENT_CHECKS")?
    } else {
        configured(root, &q.path)?
    };
    let files = check
        .files
        .iter()
        .map(|file| Ok((file.clone(), read(root, file)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    if files[&q.path] != src {
        return Err(invalid("source changed before verification"));
    }
    if independent {
        verify(root, &files, &check, report)?;
    } else {
        mutation_suite(&check, &files, &q.path, src, &mutants, report, 1)?;
    }
    for (file, contents) in files {
        if read(root, &file)? != contents {
            return Err(invalid("inputs changed during verification"));
        }
    }
    Ok(())
}

fn mutation_suite(
    check: &Check,
    files: &BTreeMap<String, String>,
    path: &str,
    src: &str,
    mutants: &[Value],
    report: &mut Value,
    parallelism: usize,
) -> Result<()> {
    let control = check_copy(check, files)?;
    let status = outcome(&control);
    report["executed"] = json!(true);
    report["control"] = control;
    if status != "passed" {
        report["status"] = json!(if status == "failed" {
            "baseline_failed"
        } else {
            "inconclusive"
        });
        return Ok(());
    }
    let previous = report["previous"].take();
    report.as_object_mut().unwrap().remove("previous");
    let mut results = Vec::new();
    let mut pending = Vec::new();
    for (index, mutant) in mutants.iter().enumerate() {
        let prior = &previous[index];
        if prior["status"] == "killed"
            && prior["start"] == mutant["start"]
            && prior["after"] == mutant["after"]
        {
            results.push(prior.clone());
        } else {
            pending.push(mutant.clone());
        }
    }
    report["reused"] = json!(results.len());
    for chunk in pending.chunks(parallelism) {
        std::thread::scope(|scope| -> Result<()> {
            let jobs: Vec<_> = chunk
                .iter()
                .map(|mutant| {
                    scope.spawn(move || {
                        let mut next = src.to_owned();
                        let start = mutant["start"].as_u64().unwrap() as usize;
                        let end = mutant["end"].as_u64().unwrap() as usize;
                        next.replace_range(start..end, mutant["after"].as_str().unwrap());
                        let mut staged = files.clone();
                        staged.insert(path.to_owned(), next);
                        check_copy(check, &staged)
                    })
                })
                .collect();
            for (mutant, job) in chunk.iter().zip(jobs) {
                let result = job
                    .join()
                    .map_err(|_| invalid("mutation worker failed"))??;
                let mut row = mutant.clone();
                row["status"] = json!(match outcome(&result) {
                    "failed" => "killed",
                    "passed" => "survived",
                    _ => "inconclusive",
                });
                row["check"] = result;
                results.push(row);
            }
            Ok(())
        })?;
    }
    report["status"] = json!(if results.iter().any(|m| m["status"] == "inconclusive") {
        "inconclusive"
    } else if results.iter().any(|m| m["status"] == "survived") {
        "survivors"
    } else {
        "all_killed"
    });
    results.sort_by_key(|r| r["start"].as_u64());
    report["mutants"] = json!(results);
    Ok(())
}
