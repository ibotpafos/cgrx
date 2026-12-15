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
}

fn invalid() -> BackendError {
    BackendError::new(
        "cgrx.invalid_validation_config",
        "check CGRX_VALIDATION root, cwd, absolute programs and timeout (1..300 seconds)",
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

pub(super) fn validate(root: &Path, impact: &Value, run: bool) -> Result<Value, BackendError> {
    let mut report = json!({"snapshot":impact["snapshot"],"base_revision":impact["base_revision"],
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
    report["executed"] = json!(true);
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
            incomplete |= result["status"] != "passed";
            report["checks"][name]
                .as_object_mut()
                .unwrap()
                .extend(result.as_object().unwrap().clone());
        }
    });
    report["status"] = json!(if failed {
        "failed"
    } else if incomplete {
        "inconclusive"
    } else {
        "passed"
    });
    Ok(report)
}

fn execute(cwd: &Path, argv: &[String], timeout: Duration) -> io::Result<Value> {
    let start = Instant::now();
    let mut log = tempfile::tempfile()?;
    let mut command = Command::new(&argv[0]);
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
    if status != "passed" {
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
