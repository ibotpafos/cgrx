//! Build bounded task evidence from one refreshed, immutable graph.
use super::graph_view::is_test_path;
use super::orient_helpers::{definition_body_ids, stem_lexical_term};
use super::scan_helpers::{ScopedQuery, syntax_document};
use super::{Runtime, RuntimeError, StoredDocument, path_in_scope};
use cgrx_core::Scope;
use cgrx_retrieval::identifier_tokens;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MAX_ROOTS: usize = 3;
const MAX_ROWS: usize = 6;

fn test_document(doc: &StoredDocument) -> bool {
    is_test_path(&doc.path)
        || doc.path.ends_with("_test.rs")
        || doc
            .path
            .rsplit('/')
            .next()
            .is_some_and(|p| p.starts_with("test_") || p == "tests.rs")
        || doc.qualified_name.starts_with("test_")
}

fn select<'a>(task: &str, documents: &[&'a StoredDocument]) -> Vec<&'a StoredDocument> {
    use rayon::prelude::*;
    use std::cmp::Reverse;
    // Name and path matches narrow the set before body inspection.

    let tokens = identifier_tokens(task);
    let terms = tokens
        .iter()
        .filter(|s| {
            s.len() >= 3
                && !matches!(
                    s.as_str(),
                    "the" | "for" | "and" | "from" | "with" | "when" | "that" | "into"
                )
        })
        .map(|s| stem_lexical_term(s).to_owned())
        .collect::<BTreeSet<_>>();
    // Count each query term once per field. Reuse path matches across
    // adjacent definitions and inspect bodies only for plausible candidates.
    let terms = &terms;
    let tokens = &tokens;
    let overlap = |text: &str| {
        identifier_tokens(text)
            .iter()
            .filter_map(|s| terms.get(stem_lexical_term(s)))
            .collect::<BTreeSet<_>>()
    };
    let mut matches: Vec<_> = documents
        .par_chunks(256)
        .flat_map_iter(|chunk| {
            let mut path = "";
            let mut directory = BTreeSet::new();
            chunk.iter().copied().filter_map(move |doc| {
                if path != doc.path.as_str() {
                    path = doc.path.as_str();
                    directory = overlap(path);
                }
                let name = overlap(&doc.qualified_name);
                if name.is_empty() && directory.is_empty() {
                    return None;
                }
                let mut score = 7 * name.len() + 2 * directory.len();
                // Preserve specific full terms when stemming conflates
                // distinct identifiers (for example, host and hosting).
                let symbol = doc.qualified_name.to_lowercase();
                score += tokens
                    .iter()
                    .filter(|t| t.len() >= 4 && symbol.contains(t.as_str()))
                    .count()
                    .min(name.len())
                    * 2;
                let body = doc.search_text.as_str();
                let mut end = 16384.min(body.len());
                while !body.is_char_boundary(end) {
                    end -= 1;
                }
                let lower = body[..end].to_lowercase();
                for term in terms {
                    if !name.contains(term) && lower.contains(term.as_str()) {
                        score += 3;
                    }
                }
                Some((
                    test_document(doc),
                    Reverse(score),
                    doc.qualified_name.len(),
                    doc,
                ))
            })
        })
        .collect();
    matches
        .sort_by_key(|(test, score, len, d)| (*test, *score, *len, d.path.as_str(), d.span_start));
    if matches.is_empty() {
        return definition_body_ids(task, documents)
            .into_iter()
            .filter_map(|id| documents.iter().copied().find(|doc| doc.node_id == id))
            .collect();
    }
    matches.into_iter().map(|(_, _, _, doc)| doc).collect()
}

impl Runtime {
    pub fn prepare_task_context(&self, task: &str, scope: &Scope) -> Result<Value, RuntimeError> {
        let stored = &*self.stored;
        let mut query = ScopedQuery::for_task(stored, scope, path_in_scope);
        let documents = query.syntax_documents(stored);
        let pool = super::extraction::worker_pool()?;
        let mut roots = query.matching_symbols(stored, task.trim(), None);
        // Explicit compound identifiers anchor a request. Ordinary words
        // in prose compete on combined evidence instead of ending the search.
        if roots.is_empty() {
            let names: BTreeSet<_> = task
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|s| s.contains('_') || identifier_tokens(s).len() > 1)
                .collect();
            for name in names {
                roots.extend(query.matching_symbols(stored, name, None));
            }
        }
        if roots.is_empty() {
            roots = pool.install(|| select(task, &documents));
        } else {
            roots.sort_by_key(|d| (test_document(d), std::cmp::Reverse(d.qualified_name.len())));
            roots.dedup_by_key(|d| d.node_id);
        }
        let mut roots: Vec<_> = roots
            .into_iter()
            .filter(|doc| syntax_document(stored, doc.node_id).is_some())
            .take(MAX_ROOTS + 1)
            .collect();
        let mut truncated = roots.len() > MAX_ROOTS;
        roots.truncate(MAX_ROOTS);
        let definitions = || {
            roots
                .iter()
                .map(|doc| {
                    let code = if doc.search_text.is_empty() {
                        doc.text.as_str()
                    } else {
                        doc.search_text.as_str()
                    };
                    let source: String = code.chars().take(4096).collect();
                    json!({
                        "symbol":doc.qualified_name, "path":doc.path,
                        "symbol_ref":self.symbol_reference(doc), "source":source,
                        "partial":source.len()<code.len(), "start":doc.span_start
                    })
                })
                .collect::<Vec<_>>()
        };
        let neighbors = || {
            let mut callers = Vec::new();
            let mut dependencies = Vec::new();
            let mut tests = Vec::new();
            let mut seen = BTreeSet::new();
            let mut more = false;
            for (index, root) in roots.iter().enumerate() {
                let mut counts = [0; 3];
                for (incoming, mut arcs) in [
                    (true, query.incoming_arcs(stored, root.node_id)),
                    (false, query.outgoing_arcs(stored, root.node_id)),
                ] {
                    // Rank direct evidence from this file first, in source order.
                    arcs.sort_by_key(|arc| {
                        arc.evidence.as_ref().map(|e| {
                            (
                                e.path.as_str() != root.path.as_str(),
                                e.path.as_str(),
                                e.span.start,
                            )
                        })
                    });
                    for arc in arcs {
                        let id = if incoming { arc.source } else { arc.target };
                        let Some(doc) = syntax_document(stored, id) else {
                            continue;
                        };
                        if !query.contains_path(&doc.path)
                            || !seen.insert((index, incoming, id, arc.kind))
                        {
                            continue;
                        }
                        let (rows, count) = if incoming && test_document(doc) {
                            (&mut tests, &mut counts[0])
                        } else if incoming {
                            (&mut callers, &mut counts[1])
                        } else {
                            (&mut dependencies, &mut counts[2])
                        };
                        if *count >= MAX_ROWS {
                            more = true;
                            continue;
                        }
                        let mut row = json!({"definition":index,"symbol":doc.qualified_name,"path":doc.path,
                            "relation":arc.kind,"start":doc.span_start});
                        if incoming
                            && let Some(e) = arc.evidence.as_ref()
                            && e.path.as_str() == doc.path.as_str()
                            && let Some(pos) = e.span.start.checked_sub(doc.body_start)
                            && let Some(prefix) = doc.search_text.as_str().get(..pos)
                        {
                            let start = prefix.char_indices().rev().nth(72).map_or(0, |(i, _)| i);
                            row["excerpt"] = json!(
                                doc.search_text.as_str()[start..]
                                    .chars()
                                    .take(200)
                                    .collect::<String>()
                            );
                        }
                        rows.push((*count, row));
                        *count += 1;
                    }
                }
            }
            // Stable ties retain root order. Give every definition one
            // slot before using a second slot for a high-fanout root.
            let mut fair = |mut rows: Vec<(usize, Value)>| {
                more |= rows.len() > MAX_ROWS;
                rows.sort_by_key(|(ordinal, _)| *ordinal);
                rows.into_iter()
                    .take(MAX_ROWS)
                    .map(|(_, row)| row)
                    .collect::<Vec<_>>()
            };
            (fair(callers), fair(dependencies), fair(tests), more)
        };
        let (definitions, (callers, dependencies, tests, more)) =
            pool.install(|| rayon::join(definitions, neighbors));
        truncated |= more || definitions.iter().any(|d| d["partial"] == true);
        let mut hints = Vec::new();
        // A test file can consist entirely of anonymous callbacks. Report
        // convention matches as file hints, never as graph-proven tests.
        for (index, root) in roots.iter().enumerate() {
            let Some((stem, ext)) = root.path.rsplit_once('.') else {
                continue;
            };
            for suffix in [".test", ".spec", "_test"] {
                let path = format!("{stem}{suffix}.{ext}");
                if let Some((path, _)) = stored.path_hashes.get_key_value(&path)
                    && query.contains_path(path)
                    && !tests.iter().chain(&hints).any(|t| t["path"] == *path)
                {
                    hints.push(json!({"definition":index,"path":path}));
                    break;
                }
            }
        }
        // Some projects mirror source modules under a separate tests tree.
        for (index, root) in roots.iter().enumerate() {
            if hints.len() >= 3 || tests.iter().chain(&hints).any(|t| t["definition"] == index) {
                continue;
            }
            let Some((stem, _)) = root
                .path
                .rsplit('/')
                .next()
                .and_then(|f| f.rsplit_once('.'))
            else {
                continue;
            };
            if identifier_tokens(stem).len() < 2 {
                continue;
            }
            let prefix = format!("{stem}.test.");
            let spec = format!("{stem}.spec.");
            if let Some(path) = stored.path_hashes.keys().find(|p| {
                let file = p.rsplit('/').next().unwrap_or_default();
                (file.starts_with(&prefix) || file.starts_with(&spec)) && query.contains_path(p)
            }) {
                hints.push(json!({"definition":index,"path":path}));
            }
        }
        let names: Vec<_> = roots
            .iter()
            .map(|r| r.qualified_name.to_lowercase())
            .collect();
        for doc in documents.iter().filter(|d| test_document(d)) {
            if roots.iter().any(|r| r.node_id == doc.node_id)
                || tests
                    .iter()
                    .any(|t| t["path"] == doc.path.as_str() && t["start"] == doc.span_start)
            {
                continue;
            }
            let symbol = doc.qualified_name.to_lowercase();
            if let Some(index) = names
                .iter()
                .position(|name| name.len() >= 3 && symbol.contains(name))
            {
                if hints.len() >= 3 {
                    truncated = true;
                    break;
                }
                hints.push(json!({"definition":index,"symbol":doc.qualified_name,"path":doc.path,"start":doc.span_start}));
            }
        }
        Ok(
            json!({"snapshot":self.snapshot(),"definitions":definitions,"callers":callers,"dependencies":dependencies,
            "tests":tests,"test_hints":hints,"truncated":truncated}),
        )
    }
}
