//! Refresh text-only native edits and TypeScript dependency changes.
use super::*;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Delta {
    pub replacements: Vec<OverlayEdit>,
    pub structural: BTreeSet<String>,
    pub imports_changed: bool,
    unchanged_edges: BTreeSet<String>,
    names: BTreeSet<String>,
}

fn ts(path: &str) -> bool {
    path.ends_with(".ts") || path.ends_with(".tsx")
}

// Both TS resolvers follow explicit re-exports and exported import
// bindings. A plain use cannot change the identity of a local export.
fn forwards_import(file: &StoredTsFileFacts) -> bool {
    use cgrx_languages::{ts_declarations, ts_imports};
    let f = &file.facts;
    f.exports.values().flatten().any(|e| match e {
        ts_imports::Export::From { .. } => true,
        ts_imports::Export::Local(name) => f.imports.iter().any(|i| i.local == *name),
    }) || f.declaration_facts.as_ref().is_none_or(|d| {
        d.exports.values().flatten().any(|e| match e {
            ts_declarations::Export::From { .. } => true,
            ts_declarations::Export::Local { local, .. } => {
                d.imports.iter().any(|i| i.local == *local)
            }
        })
    })
}

impl Delta {
    /// Ambient changes can affect consumers without a direct import.
    pub fn record(
        &mut self,
        stored: &StoredIndex,
        path: &str,
        new: &mut extraction::ExtractedPath,
    ) -> Option<Range<usize>> {
        if !new.parser_error_ranges.is_empty()
            || stored
                .coverage
                .parser_error_ranges
                .iter()
                .any(|r| r.path == path)
        {
            return None;
        }
        let ts_facts = if ts(path) {
            let old = stored.ts_files.get(path)?;
            let facts = new.ts_file.as_ref()?;
            if path.ends_with(".d.ts")
                || old.inventory_only
                || stored.path_hashes.get(path) != Some(&old.source_hash)
                || [&old.facts, facts].iter().any(|f| {
                    !f.valid
                        || f.declaration_facts
                            .as_ref()
                            .is_none_or(|d| d.ambient_augmentation || !d.augmentations.is_empty())
                })
            {
                return None;
            }
            Some((&old.facts, facts))
        } else {
            // Rust name resolution also depends on Cargo-facing file facts.
            // Structural Rust edits use the complete resolver.
            let facts = new.rust_file.as_ref()?;
            if stored.rust_files.get(path) != Some(facts) || !new.dynamic_dispatch.is_empty() {
                return None;
            }
            None
        };
        let start = stored.documents.partition_point(|d| d.path.as_str() < path);
        let end = stored
            .documents
            .partition_point(|d| d.path.as_str() <= path);
        let previous = &stored.documents[start..end];
        new.documents.sort_by_key(|d| (d.span_start, d.node_id));
        if ts_facts.is_none_or(|(old, new)| old == new)
            && previous.len() == new.documents.len()
            && previous.iter().zip(&new.documents).all(|(a, b)| {
                let mut copy = a.clone();
                copy.text = b.text.clone();
                copy.search_text = b.search_text.clone();
                copy.semantic_fingerprint = b.semantic_fingerprint.clone();
                &copy == b
            })
        {
            self.unchanged_edges.insert(path.to_owned());
            return Some(start..end);
        }
        let (old, facts) = ts_facts?;
        self.structural.insert(path.to_owned());
        self.imports_changed |=
            ts_helpers::ts_module_specifiers(old) != ts_helpers::ts_module_specifiers(facts);
        for doc in previous
            .iter()
            .chain(&new.documents)
            .filter(|d| d.provenance == "SYNTAX")
        {
            self.names.insert(doc.qualified_name.to_string());
        }
        None
    }

    fn reverse(stored: &StoredIndex) -> BTreeMap<String, Vec<String>> {
        // Include unresolved imports too. A new export can resolve a previous miss.
        let mut reverse = BTreeMap::<String, Vec<String>>::new();
        for (path, file) in &stored.ts_files {
            if file.inventory_only {
                continue;
            }
            for module in ts_helpers::ts_module_specifiers(&file.facts) {
                let mapped = ts_config::mapped(path, module, &stored.ts_resolution_configs);
                for candidate in cgrx_languages::ts_imports::module_candidates(
                    path,
                    mapped.as_deref().unwrap_or(module),
                ) {
                    if stored.ts_files.contains_key(&candidate) {
                        reverse.entry(candidate).or_default().push(path.clone());
                    }
                }
            }
        }
        reverse
    }

    fn affected(
        &self,
        stored: &StoredIndex,
        paths: &mut ts_helpers::ModulePaths,
    ) -> BTreeSet<String> {
        let reverse = paths.reverse.get_or_insert_with(|| Self::reverse(stored));
        let mut affected = self.structural.clone();
        let mut pending = Vec::from_iter(self.structural.iter().cloned());
        while let Some(path) = pending.pop() {
            for caller in reverse.get(path.as_str()).into_iter().flatten() {
                if affected.insert(caller.to_owned()) && forwards_import(&stored.ts_files[caller]) {
                    pending.push(caller.to_owned());
                }
            }
        }
        // Legacy unqualified calls may gain or lose a unique global target.
        for doc in &stored.documents {
            if doc.provenance == "CALLS"
                && self
                    .names
                    .contains(arc_resolution::split_call_target(&doc.qualified_name).1)
            {
                affected.insert(doc.path.to_string());
            }
        }
        affected
    }

    pub fn apply(self, stored: &mut StoredIndex, paths: &mut ts_helpers::ModulePaths) {
        scan_helpers::rebase_arc_evidence(stored, &self.unchanged_edges);
        if self.structural.is_empty() {
            return;
        }
        scan_helpers::normalize_documents(stored);
        let affected = self.affected(stored, paths);
        // Other languages can use global name resolution. Keep their source
        // sites and all target declarations visible to the existing resolvers.
        let include = |path: &str| !ts(path) || affected.contains(path);
        let projection = stored
            .documents
            .iter()
            .filter(|doc| doc.provenance == "SYNTAX" || include(&doc.path))
            .cloned()
            .collect();
        let documents = std::mem::replace(&mut stored.documents, projection);
        let mut kept = std::mem::take(&mut stored.arcs);
        kept.retain(|a| a.evidence.as_ref().is_some_and(|e| !include(&e.path)));
        stored.arcs = scan_helpers::rebuild_document_arcs(stored, include, paths);
        php_resolution::normalize(stored);
        scan_helpers::refresh_proof_gaps_with_paths(stored, paths);
        stored.documents = documents;
        stored.arcs.extend(kept);
        stored.arcs.sort_by(|a, b| {
            (a.source, a.target, a.kind, &a.evidence).cmp(&(
                b.source,
                b.target,
                b.kind,
                &b.evidence,
            ))
        });
        stored.arcs.dedup();
        scan_helpers::rebuild_query_index(stored);
    }
}
