//! Suggestions only. Never pass log contents to Git or copy diagnostics into a plan.
use super::*;
use crate::runtime::git_bytes;
use std::path::Path;

fn history(root: &Path, revision: &str, path: &str) -> Value {
    // Match commit subjects locally. Return only object IDs and a weak signal,
    // since neither commit messages nor file history prove causality.
    let Ok(data) = git_bytes(
        root,
        &[
            "--literal-pathspecs",
            "log",
            "--no-show-signature",
            "-8",
            "--format=%H%x00%s",
            revision,
            "--",
            path,
        ],
    ) else {
        return Value::Null;
    };
    let text = String::from_utf8_lossy(&data);
    let mut rows: Vec<_> = text
        .lines()
        .filter_map(|line| {
            let (oid, title) = line.split_once('\0')?;
            if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            let lower = title.to_lowercase();
            let hint = lower.split(|c: char| !c.is_alphanumeric()).any(|word| {
                matches!(word, "fix" | "fixes" | "bugfix" | "revert") || word.starts_with("исправ")
            });
            Some(json!({"commit":oid,"fix_hint":hint}))
        })
        .collect();
    rows.sort_by_key(|r| r["fix_hint"] != true);
    rows.truncate(3);
    Value::Array(rows)
}

impl Runtime {
    pub fn populate_fix(&self, root: &Path, packet: &mut Value) {
        let failure = &packet["failure"];
        let target = &packet["definitions"][0];
        if failure["status"] != "located" || target["verified"] != true {
            packet["fix"] = json!({"status":if failure["status"]=="located"{"insufficient_context"}else{"unresolved"},
                "options":[],"verify":["reproduce_with_indexed_location"]});
            return;
        }
        let code = failure["code"].as_str().unwrap_or_default();
        let (kind, options) = match code {
            "TS2322" | "E0308" => (
                "type_mismatch",
                [
                    "Correct the assigned or returned value to match its declared type.",
                    "If the contract changed intentionally, update the declaration and its consumers.",
                ],
            ),
            "TS2367" => (
                "comparison",
                [
                    "Compare values of the same type after checking the input contract.",
                    "If narrowing made this branch unreachable, correct the guard or remove the obsolete branch.",
                ],
            ),
            "TS2345" | "TS2554" | "E0061" => (
                "call_signature",
                [
                    "Match argument types, order and count to the callee.",
                    "If the interface changed, migrate all affected callers and tests.",
                ],
            ),
            "TS2304" | "E0425" | "TS2307" => (
                "resolution",
                [
                    "Check the local binding, import path and export.",
                    "If the symbol moved, use the supported replacement and update consumers.",
                ],
            ),
            "TS18047" | "TS18048" | "TS2532" => (
                "nullable_value",
                [
                    "Handle absent input before use.",
                    "If absence violates the contract, validate at the input boundary.",
                ],
            ),
            _ => (
                "inspect_frame",
                [
                    "Reproduce the failure and compare inputs at this frame with the caller contract.",
                    "Trace the first invalid value upstream before choosing an edit.",
                ],
            ),
        };
        let mut verify = vec!["reproduce"];
        if !code.is_empty() {
            verify.push("typecheck");
        }
        verify.push(
            if ["tests", "test_hints"]
                .iter()
                .any(|k| packet[k].as_array().is_some_and(|v| !v.is_empty()))
            {
                "run_related_tests"
            } else {
                "add_regression_test"
            },
        );
        if packet["callers"].as_array().is_some_and(|v| !v.is_empty()) {
            verify.push("check_callers");
        }
        verify.push("rerun_failing_command");
        packet["fix"] = json!({"status":"proposed","kind":kind,"options":options,"verify":verify,
            "history":history(root,&self.snapshot().repo_revision,target["path"].as_str().unwrap())});
    }
}
