//! Suggested changes are grouped by candidate. Proven edges and file
//! conventions deliberately produce different actions.
use super::super::StoredIndex;
use super::{Scope, ScopedQuery, Value, identifier_tokens, json};
use std::collections::{BTreeMap, BTreeSet};

fn test_stem(path: &str) -> Option<&str> {
    let (stem, _) = path.rsplit('/').next()?.rsplit_once('.')?;
    (identifier_tokens(stem).len() >= 2).then_some(stem)
}

pub(super) struct Evidence {
    pub callers: Vec<Value>,
    pub dependencies: Vec<Value>,
    pub tests: Vec<Value>,
    pub hints: Vec<Value>,
    pub related: Vec<Value>,
}

fn step(mut row: Value, action: &str) -> Value {
    row.as_object_mut().unwrap().remove("definition");
    row["action"] = json!(action);
    row
}

impl Evidence {
    pub(super) fn populate<'a, F: FnMut(&str, &Scope) -> bool>(
        self,
        packet: &mut Value,
        stored: &'a StoredIndex,
        scope: &mut ScopedQuery<'a, F>,
    ) {
        let candidates = packet["candidates"].as_array_mut().unwrap();
        if candidates.is_empty() {
            return;
        }
        let imports = scope.import_documents(stored);
        let mut more = false;
        for (i, candidate) in candidates.iter_mut().enumerate() {
            let mut steps = Vec::new();
            for row in self.dependencies.iter().filter(|r| r["definition"] == i) {
                steps.push(step(row.clone(), "review_dependency"));
            }
            let related = || self.related.iter().filter(|r| r["definition"] == i);
            for row in related().filter(|r| r["action"] == "compare_usage") {
                steps.push(step(row.clone(), "compare_usage"));
            }
            steps.push(json!({"action":"edit_if_confirmed"}));
            let mut caller_stems = BTreeMap::new();
            for row in self.callers.iter().filter(|r| r["definition"] == i) {
                steps.push(step(row.clone(), "review_caller"));
                if let Some(stem) = row["path"].as_str().and_then(test_stem) {
                    caller_stems.insert(stem, "caller_filename");
                }
            }
            for row in related().filter(|r| r["action"] == "review_indirect_caller") {
                steps.push(step(row.clone(), "review_indirect_caller"));
            }
            // A re-export or an unresolved module may hide the actual edge.
            // Name-only matches must not acquire the status of proven calls.
            let symbol = candidate["symbol"].as_str().unwrap();
            let mut import_tests = Vec::new();
            let mut counts = [0; 2];
            for doc in imports
                .iter()
                .filter(|d| d.qualified_name == symbol && candidate["path"] != d.path.as_str())
            {
                let path = doc.path.as_str();
                if steps.iter().chain(&import_tests).any(|s| s["path"] == path) {
                    continue;
                }
                let test = super::test_document(doc);
                let count = &mut counts[usize::from(test)];
                if *count >= 2 {
                    more = true;
                    continue;
                }
                *count += 1;
                let hint = json!({"action":if test {"inspect_test_hint"}else{"inspect_import_hint"},"path":path,"basis":"import_name"});
                if test {
                    import_tests.push(hint);
                } else {
                    if let Some(stem) = test_stem(path) {
                        caller_stems.entry(stem).or_insert("importer_filename");
                    }
                    steps.push(hint);
                }
            }
            let mut files = BTreeSet::new();
            for row in self
                .tests
                .iter()
                .chain(related().filter(|r| r["action"] == "run_test"))
                .filter(|r| r["definition"] == i)
            {
                files.insert(row["path"].as_str().unwrap());
                steps.push(step(row.clone(), "run_test"));
            }
            let linked_tests = !files.is_empty();
            for hint in self
                .hints
                .iter()
                .filter(|r| r["definition"] == i)
                .chain(&import_tests)
            {
                if files.insert(hint["path"].as_str().unwrap()) {
                    steps.push(step(hint.clone(), "inspect_test_hint"));
                }
            }
            // Mirrored unit tests frequently exercise an exported entry point
            // rather than the helper that the task names.
            if files.is_empty() && !caller_stems.is_empty() {
                for path in stored.path_hashes.keys() {
                    let name = path.rsplit('/').next().unwrap_or_default();
                    if let Some((stem, _)) = name
                        .split_once(".test.")
                        .or_else(|| name.split_once(".spec."))
                        && let Some(basis) = caller_stems.get(stem)
                        && scope.contains_path(path)
                    {
                        steps.push(json!({"action":"inspect_test_hint","path":path,"basis":basis}));
                        break;
                    }
                }
            }
            if !linked_tests {
                steps.push(json!({"action":"add_regression_test","if":"no existing coverage"}));
            }
            candidate["steps"] = Value::Array(steps);
        }
        if more {
            packet["truncated"] = json!(true);
        }
    }
}
