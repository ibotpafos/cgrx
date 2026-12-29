//! Combine one review with the validation preview for the same graph.
use super::super::{scan_helpers::matching_symbols, task_terms::test_document};
use super::*;

impl Runtime {
    pub fn populate_test_plan(&self, review: &Value, preview: &mut Value, limit: usize) {
        let mut cases = Vec::new();
        let mut boundaries = Vec::new();
        let mut gaps = Vec::new();
        for change in review["changes"].as_array().unwrap() {
            let path = change["path"].as_str().unwrap();
            let symbol = change["symbol"].as_str().unwrap();
            let case = |kind: &str, check: &str| json!({"path":path,"symbol":symbol,"kind":kind,"check":check});
            if change["change"] == "removed" {
                cases.push(case("removal","Exercise the replacement through existing callers and check for stale references."));
                continue;
            }
            let matches = matching_symbols(&self.stored, symbol, Some(path));
            let [doc] = matches.as_slice() else {
                preview["partial"] = json!(true);
                continue;
            };
            if test_document(doc) {
                continue;
            }
            if change["review_contract"] == true {
                cases.push(case("contract","Check existing callers against the new signature, including omitted arguments and return values."));
            } else {
                cases.push(case("behavior",if change["change"]=="added"{"Exercise a valid input and assert the specified result and side effects."}else{"Reproduce the changed behavior and compare an unaffected input with the baseline."}));
            }
            // These are prompts for test design, never assertions of coverage.
            let source = doc.search_text.as_str();
            if let Some(status) = source
                .split_once("status === ")
                .and_then(|(_, rhs)| {
                    rhs.split(|c: char| !c.is_ascii_digit())
                        .next()?
                        .parse::<u16>()
                        .ok()
                })
                .filter(|n| (100..600).contains(n))
            {
                boundaries.push(case("http_status", &format!(
                    "Compare HTTP {status} with another status using the same response body. Verify the selected branch and fallback."
                )));
            }
            if source.contains("null") || source.contains("undefined") || source.contains("?:") {
                boundaries.push(case("optional_input","Compare missing, empty and valid input. Assert the documented fallback or error."));
            }
            if source.contains("encodeURIComponent(") {
                boundaries.push(case("encoding","Use a value with spaces, Unicode and reserved characters. Verify a single round-trip decode and intact URL structure."));
            }
            if source.contains(".trim()") || source.contains(".toLowerCase()") {
                boundaries.push(case("normalization","Compare whitespace and case variants with a distinct value. Verify unrelated input is preserved or rejected as specified."));
            }
            if source.contains("throw ") || source.contains("catch ") || source.contains("Err(") {
                boundaries.push(case("failure","Trigger the error path. Check the reported error and absence of unintended writes."));
            }
            if boundaries
                .last()
                .is_none_or(|b| b["path"] != path || b["symbol"] != symbol)
            {
                boundaries.push(case(
                    "boundary",
                    "Exercise an invalid or boundary input and assert the documented outcome.",
                ));
            }
        }
        for warning in review["warnings"].as_array().unwrap() {
            cases.insert(0,json!({"path":warning["path"],"symbol":warning["caller"],"kind":"retained_call",
                "target":warning["target"],"check":"Compile and exercise this call after removing the old definition."}));
        }
        for row in review["consumers"].as_array().unwrap() {
            if row["basis"] == "call" {
                cases.push(json!({"path":row["path"],"symbol":row["caller"],"kind":"consumer","target":row["target"],
                    "check":"Exercise this caller and verify how it handles the changed result."}));
            }
        }
        for finding in review["findings"].as_array().unwrap() {
            if finding["rule"] == "NO_TEST_HINT" {
                gaps.push(finding["path"].clone());
            }
        }
        cases.extend(boundaries);
        if cases.len() > limit {
            cases.truncate(limit);
            preview["partial"] = json!(true);
            preview["truncated"] = json!(true);
        }
        preview["cases"] = json!(cases);
        preview["needs_test_search"] = json!(gaps);
        preview["file_checks"] = review["file_changes"].clone();
        preview["coverage_gaps"] = review["coverage_gaps"].clone();
        preview["coverage_gap_count"] = review["coverage_gap_count"].clone();
        preview["page_gaps"] = review["page_gaps"].clone();
        preview["page_gap_count"] = review["page_gap_count"].clone();
        preview["review_status"] = review["status"].clone();
        if review["partial"] == true || review["truncated"] == true {
            preview["partial"] = json!(true);
        }
        preview["partial_reason"] = review["partial_reason"].clone();
        preview["changed_paths"] = review["changed_paths"].clone();
    }
}
