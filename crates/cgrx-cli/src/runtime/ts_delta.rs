//! Refresh a native overlay without carrying dependency decisions across snapshots.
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

impl Delta {
    /// Ambient changes can affect consumers without a direct import.
    pub fn record(
        &mut self,
        stored: &StoredIndex,
        path: &str,
        new: &mut extraction::ExtractedPath,
    ) -> Option<Range<usize>> {
        let old = stored.ts_files.get(path)?;
        let facts = new.ts_file.as_ref()?;
        if !ts(path)
            || path.ends_with(".d.ts")
            || old.inventory_only
            || stored.path_hashes.get(path) != Some(&old.source_hash)
            || !new.parser_error_ranges.is_empty()
            || stored
                .coverage
                .parser_error_ranges
                .iter()
                .any(|r| r.path == path)
            || [&old.facts, facts].iter().any(|f| {
                !f.valid
                    || f.declaration_facts
                        .as_ref()
                        .is_none_or(|d| d.ambient_augmentation || !d.augmentations.is_empty())
            })
        {
            return None;
        }
        let start = stored.documents.partition_point(|d| d.path.as_str() < path);
        let end = stored
            .documents
            .partition_point(|d| d.path.as_str() <= path);
        let previous = &stored.documents[start..end];
        new.documents.sort_by_key(|d| (d.span_start, d.node_id));
        if &old.facts == facts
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
        self.structural.insert(path.to_owned());
        self.imports_changed |=
            ts_helpers::ts_module_specifiers(&old.facts) != ts_helpers::ts_module_specifiers(facts);
        for doc in previous
            .iter()
            .chain(&new.documents)
            .filter(|d| d.provenance == "SYNTAX")
        {
            self.names.insert(doc.qualified_name.to_string());
        }
        None
    }

    fn affected(&self, stored: &StoredIndex) -> BTreeSet<String> {
        let mut affected = self.structural.clone();
        // Include unresolved imports too. A new export can resolve a previous miss.
        let mut reverse = BTreeMap::<&str, Vec<&str>>::new();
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
                    if let Some((target, _)) = stored.ts_files.get_key_value(&candidate) {
                        reverse.entry(target).or_default().push(path);
                    }
                }
            }
        }
        let mut pending = Vec::from_iter(self.structural.iter().cloned());
        while let Some(path) = pending.pop() {
            for &caller in reverse.get(path.as_str()).into_iter().flatten() {
                if affected.insert(caller.to_owned()) {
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

    pub fn apply(self, stored: &mut StoredIndex) {
        for arc in &mut stored.arcs {
            if let Some(e) = &mut arc.evidence
                && self.unchanged_edges.contains(&e.path)
            {
                e.source_hash = stored.path_hashes[&e.path];
            }
        }
        if self.structural.is_empty() {
            return;
        }
        scan_helpers::normalize_documents(stored);
        let affected = self.affected(stored);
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
        stored.arcs = scan_helpers::rebuild_document_arcs(stored, include);
        php_resolution::normalize(stored);
        scan_helpers::refresh_proof_gaps(stored);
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
