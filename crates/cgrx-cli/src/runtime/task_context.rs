//! Build bounded task evidence from one refreshed, immutable graph.
use super::graph_view::is_test_path;
use super::orient_helpers::definition_body_ids;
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
    let words: BTreeSet<_> = task
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.chars().count() >= 3 || *s == task.trim())
        .map(str::to_lowercase)
        .collect();
    let mut ranked = documents
        .iter()
        .copied()
        .filter(|doc| words.contains(&doc.qualified_name.to_lowercase()))
        .collect::<Vec<_>>();
    ranked.sort_by_key(|doc| {
        (
            test_document(doc),
            std::cmp::Reverse(doc.qualified_name.len()),
        )
    });
    if !ranked.is_empty() {
        return ranked;
    }
    let terms = identifier_tokens(task)
        .into_iter()
        .filter(|t| t.len() >= 3)
        .collect::<BTreeSet<_>>();
    let mut matches = documents
        .iter()
        .copied()
        .filter_map(|doc| {
            let tokens = identifier_tokens(&doc.qualified_name);
            let score = tokens.iter().filter(|t| terms.contains(*t)).count();
            (score > 0).then_some((
                std::cmp::Reverse(score),
                test_document(doc),
                tokens.len(),
                doc,
            ))
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(score, test, len, _)| (*score, *test, *len));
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
        let mut query = ScopedQuery::new(stored, scope, path_in_scope);
        let documents = query.syntax_documents(stored);
        let mut roots = select(task, &documents);
        roots.retain(|doc| syntax_document(stored, doc.node_id).is_some());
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
                        let rows = if incoming && test_document(doc) {
                            &mut tests
                        } else if incoming {
                            &mut callers
                        } else {
                            &mut dependencies
                        };
                        if rows.len() >= MAX_ROWS {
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
                        rows.push(row);
                    }
                }
            }
            (callers, dependencies, tests, more)
        };
        let pool = super::extraction::worker_pool()?;
        let (definitions, (callers, dependencies, tests, more)) =
            pool.install(|| rayon::join(definitions, neighbors));
        truncated |= more || definitions.iter().any(|d| d["partial"] == true);
        let mut hints = Vec::new();
        for doc in documents.iter().filter(|d| test_document(d)) {
            if roots.iter().any(|r| r.node_id == doc.node_id)
                || tests
                    .iter()
                    .any(|t| t["path"] == doc.path.as_str() && t["start"] == doc.span_start)
            {
                continue;
            }
            if let Some(index) = roots.iter().position(|r| {
                r.qualified_name.len() >= 3
                    && doc
                        .qualified_name
                        .to_lowercase()
                        .contains(&r.qualified_name.to_lowercase())
            }) {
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
