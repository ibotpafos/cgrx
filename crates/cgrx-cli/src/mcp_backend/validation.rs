//! Trusted operator configuration only. No shell, command or cwd from the MCP client.
use super::*;
use std::io::{self, Seek, SeekFrom};
use std::process::{Command, Stdio};
use std::thread;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    cwd: PathBuf,
    tests: Option<Vec<String>>,
    lint: Option<Vec<String>>,
    typecheck: Option<Vec<String>>,
    timeout_seconds: Option<u64>,
    #[serde(default)]
    independent_files: BTreeMap<String, Vec<PathBuf>>,
    #[serde(default)]
    graph_tests: bool,
}

// One last successful invocation per check, owned by this worktree backend.
pub(super) type Cache = BTreeMap<&'static str, blake3::Hash>;

// HEAD identifies committed inputs. Hash actual unstaged, staged and untracked
// contents, including configuration files outside the language graph.
fn changes(root: &Path) -> Option<BTreeMap<String, blake3::Hash>> {
    let mut paths = BTreeSet::new();
    for args in [
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--name-only",
            "-z",
            "HEAD",
            "--",
        ][..],
        &["ls-files", "--others", "--exclude-standard", "-z", "--"][..],
    ] {
        let output = Command::new(cgrx_cli::git_executable())
            .current_dir(root)
            .args(args)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        for path in std::str::from_utf8(&output.stdout)
            .ok()?
            .split_terminator('\0')
        {
            paths.insert(path.to_owned());
        }
    }
    let mut remaining = 64 * 1024 * 1024u64;
    let mut result = BTreeMap::new();
    for path in paths {
        let full = root.join(&path);
        let mut h = blake3::Hasher::new();
        match fs::symlink_metadata(&full) {
            Ok(m) if m.is_file() && full.canonicalize().ok()? == full => {
                remaining = remaining.checked_sub(m.len())?;
                h.update(b"file");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    h.update(&m.permissions().mode().to_le_bytes());
                }
                if io::copy(&mut fs::File::open(full).ok()?.take(m.len() + 1), &mut h).ok()?
                    != m.len()
                {
                    return None;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                h.update(b"deleted");
            }
            _ => return None,
        }
        result.insert(path, h.finalize());
    }
    Some(result)
}

fn key(
    impact: &Value,
    raw: &str,
    argv: &[String],
    files: &BTreeMap<String, blake3::Hash>,
    independent: Option<&Vec<PathBuf>>,
    cwd: &Path,
    graph: Option<(blake3::Hash, &Path)>,
) -> Option<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    let program = fs::metadata(&argv[0]).ok()?;
    h.update(
        &serde_json::to_vec(&(
            raw,
            argv,
            program.len(),
            program.modified().ok()?,
            &impact["base_revision"],
            &impact["snapshot"]["repo_revision"],
        ))
        .ok()?,
    );
    if let Some((digest, _)) = graph {
        h.update(b"test-graph").update(digest.as_bytes());
    } else if independent.is_none() {
        h.update(&serde_json::to_vec(&impact["snapshot"]).ok()?);
    }
    for (name, hash) in files {
        let path = Path::new(name);
        // All reachable TS contents are already included in the graph hash.
        // Preserve configs, declarations and changes outside the test workspace.
        if let Some((_, workspace)) = graph
            && path.starts_with(workspace)
            && name.ends_with(".ts")
            && !name.ends_with(".d.ts")
            && !name.ends_with(".config.ts")
            && !name.ends_with("setup.ts")
            && !argv.iter().any(|a| cwd.join(a).ends_with(path))
        {
            continue;
        }
        // Only exact operator declarations may narrow the dependency set.
        // Never omit files selected as command arguments.
        if independent.is_some_and(|paths| paths.iter().any(|p| p == path))
            && !argv
                .iter()
                .any(|a| a.starts_with("./") && cwd.join(a).ends_with(path))
        {
            continue;
        }
        h.update(name.as_bytes())
            .update(&[0])
            .update(hash.as_bytes());
    }
    Some(h.finalize())
}

fn invalid() -> BackendError {
    BackendError::new(
        "cgrx.invalid_validation_config",
        "check CGRX_VALIDATION root, cwd, independent_files, absolute programs and timeout (1..300 seconds)",
    )
}

fn selected(cwd: &Path, root: &Path, path: &str) -> Option<String> {
    let full = root.join(path);
    let rel = full.strip_prefix(cwd).ok()?;
    if !full.is_file() || full.canonicalize().ok()? != full || path.chars().any(char::is_control) {
        return None;
    }
    Some(format!("./{}", rel.to_str()?))
}

pub(super) fn validate(
    root: &Path,
    impact: &Value,
    run: bool,
    incremental: bool,
    cache: &mut Cache,
    runtime: &Runtime,
) -> Result<Value, BackendError> {
    let mut report = json!({"snapshot":impact["snapshot"],"base_revision":impact["base_revision"],
        "analysis_cache_hit":impact["analysis_cache_hit"],
        "partial":impact["partial"],"truncated":impact["truncated"],"coverage_gaps":impact["coverage_gaps"],
        "unindexed_changed_paths":impact["unindexed_changed_paths"],
        "tests":impact["tests"],"checks":{},"executed":false,"status":"unconfigured"});
    let Some(raw) = env::var_os("CGRX_VALIDATION") else {
        return Ok(report);
    };
    let mut configs: BTreeMap<PathBuf, Config> =
        serde_json::from_str(raw.to_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let Some(cfg) = configs.remove(root) else {
        return Ok(report);
    };
    if cfg.independent_files.iter().any(|(name, paths)| {
        !matches!(name.as_str(), "tests" | "lint" | "typecheck")
            || paths.is_empty()
            || paths.iter().any(|p| {
                p.as_os_str().is_empty()
                    || p.components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_)))
            })
    }) {
        return Err(invalid());
    }
    let cwd = root.join(cfg.cwd).canonicalize().map_err(|_| invalid())?;
    let seconds = cfg.timeout_seconds.unwrap_or(60);
    if !cwd.starts_with(root) || !cwd.is_dir() || !(1..=300).contains(&seconds) {
        return Err(invalid());
    }
    let paths = impact["changed_paths"].as_array().unwrap();
    if paths.is_empty() && impact["unindexed_changed_path_count"] == 0 {
        report["status"] = json!(if impact["partial"] == true {
            "inconclusive"
        } else {
            "no_changes"
        });
        return Ok(report);
    }
    let mut scoped = false;
    let mut incomplete = impact["partial"] == true;
    let mut lint = Vec::new();
    for row in paths {
        let path = row.as_str().unwrap();
        if !root.join(path).starts_with(&cwd) {
            incomplete = true;
            continue;
        }
        scoped = true;
        if matches!(
            path.rsplit('.').next(),
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts")
        ) && let Some(file) = selected(&cwd, root, path)
        {
            lint.push(file);
        }
    }
    let tests: Vec<_> = impact["tests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| selected(&cwd, root, row["path"].as_str()?))
        .collect();
    incomplete |= tests.len() != impact["tests"].as_array().unwrap().len();
    let graph_inputs = || {
        let workspace = cwd.strip_prefix(root).ok()?;
        let paths = tests
            .iter()
            .map(|p| Some(workspace.join(p.strip_prefix("./")?).to_str()?.to_owned()))
            .collect::<Option<Vec<_>>>()?;
        Some((runtime.test_dependency_hash(root, paths)?, workspace))
    };
    let graph = (run
        && incremental
        && cfg.graph_tests
        && cfg.tests.is_some()
        && !cfg.independent_files.contains_key("tests"))
    .then(graph_inputs)
    .flatten();
    let mut jobs = Vec::new();
    for (name, cmd, files) in [
        ("tests", cfg.tests, tests),
        ("lint", cfg.lint, lint),
        ("typecheck", cfg.typecheck, vec![]),
    ] {
        let Some(mut argv) = cmd else { continue };
        if !argv.first().is_some_and(|p| Path::new(p).is_absolute()) {
            return Err(invalid());
        }
        if !scoped || (name != "typecheck" && files.is_empty()) {
            report["checks"][name] = json!({"status":"skipped","reason":"no_matching_files"});
            incomplete = true;
            continue;
        }
        report["checks"][name] = json!({"status":"planned","files":files});
        argv.extend(files);
        jobs.push((name, argv));
    }
    report["partial"] = json!(incomplete);
    if jobs.is_empty() {
        report["status"] = json!("inconclusive");
        return Ok(report);
    }
    if !run {
        report["status"] = json!("planned");
        return Ok(report);
    }
    let state = incremental.then(|| changes(root)).flatten();
    let mut keys = Cache::new();
    jobs.retain(|(name, argv)| {
        report["checks"][name]["cached"] = json!(false);
        let Some(k) = state.as_ref().and_then(|files| {
            key(
                impact,
                raw.to_str()?,
                argv,
                files,
                cfg.independent_files.get(*name),
                &cwd,
                if *name == "tests" { graph } else { None },
            )
        }) else {
            cache.remove(name);
            return true;
        };
        if cache.get(name) == Some(&k) {
            report["checks"][name]["status"] = json!("passed");
            report["checks"][name]["cached"] = json!(true);
            report["checks"][name]["elapsed_ms"] = json!(0);
            return false;
        }
        cache.remove(name);
        keys.insert(*name, k);
        true
    });
    report["executed"] = json!(!jobs.is_empty());
    let mut failed = false;
    thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|(name, argv)| {
                (
                    *name,
                    scope.spawn(|| execute(&cwd, argv, Duration::from_secs(seconds))),
                )
            })
            .collect();
        for (name, handle) in handles {
            let result = handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("validation worker failed")))
                .unwrap_or_else(|e| json!({"status":"error","diagnostic":e.to_string()}));
            failed |= result["status"] == "failed";
            if result["status"] == "passed"
                && let Some(key) = keys.get(name)
            {
                cache.insert(name, *key);
            }
            incomplete |= result["status"] != "passed";
            report["checks"][name]
                .as_object_mut()
                .unwrap()
                .extend(result.as_object().unwrap().clone());
        }
    });
    report["status"] = json!(if state.is_some() && state != changes(root) {
        "stale"
    } else if failed {
        "failed"
    } else if incomplete {
        "inconclusive"
    } else {
        "passed"
    });
    Ok(report)
}

fn execute(cwd: &Path, argv: &[String], timeout: Duration) -> io::Result<Value> {
    execute_check(cwd, argv, timeout, false)
}

pub(crate) fn isolated_check(cwd: &Path, argv: &[String], timeout: Duration) -> io::Result<Value> {
    execute_check(cwd, argv, timeout, true)
}

fn execute_check(
    cwd: &Path,
    argv: &[String],
    timeout: Duration,
    isolated: bool,
) -> io::Result<Value> {
    let start = Instant::now();
    let mut log = tempfile::tempfile()?;
    let mut command = Command::new(&argv[0]);
    if isolated {
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", cwd)
            .env("TMPDIR", cwd);
    }
    command
        .current_dir(cwd)
        .args(&argv[1..])
        .env_remove("CGRX_VALIDATION")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let (status, code) = loop {
        if let Some(exit) = child.try_wait()? {
            if isolated && exit.code().is_none() {
                break ("interrupted", None);
            }
            break (
                if exit.success() { "passed" } else { "failed" },
                exit.code(),
            );
        }
        if start.elapsed() >= timeout {
            #[cfg(unix)]
            let _ = Command::new("/bin/kill")
                .arg("-KILL")
                .arg(format!("-{}", child.id()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            child.wait()?;
            break ("timeout", None);
        }
        thread::sleep(Duration::from_millis(10));
    };
    let mut result =
        json!({"status":status,"exit_code":code,"elapsed_ms":start.elapsed().as_millis()});
    if status != "passed" && !isolated {
        log.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        log.take(16384).read_to_end(&mut bytes)?;
        let output = String::from_utf8_lossy(&bytes);
        let offset = output
            .find("error TS")
            .or_else(|| output.find("FAIL"))
            .unwrap_or(0);
        let start = output[..offset].rfind('\n').map_or(0, |n| n + 1);
        result["diagnostic"] = json!(output[start..].chars().take(1200).collect::<String>());
    }
    Ok(result)
}
