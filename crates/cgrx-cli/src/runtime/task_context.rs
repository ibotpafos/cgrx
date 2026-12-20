//! Build bounded task evidence from one refreshed, immutable graph.
use super::scan_helpers::{ScopedQuery, syntax_document};
use super::task_terms::{TaskIndex, test_document};
use super::{Runtime, RuntimeError, path_in_scope};
use cgrx_core::Scope;
use cgrx_retrieval::identifier_tokens;
use serde_json::{Value, json};
use std::collections::BTreeSet;
mod edit;
mod examples;
mod fix;
mod plan;

pub(super) const MAX_ROOTS: usize = 3;
const MAX_ROWS: usize = 6;

enum Packet<'a> {
    Examples,
    Context,
    Plan,
    Edit,
    Failure(&'a str, usize, usize),
}

impl Runtime {
    pub fn implementation_examples(
        &self,
        task: &str,
        scope: &Scope,
    ) -> Result<Value, RuntimeError> {
        self.mcp_packet(task, scope, Packet::Examples)
    }
    pub fn refresh_task_vectors(&self) {
        if self.stored.functions.active() {
            self.stored
                .functions
                .start(&self.stored.graph, &self.state_root);
        }
    }

    pub fn prepare_mcp_task_context(
        &self,
        task: &str,
        scope: &Scope,
    ) -> Result<Value, RuntimeError> {
        self.mcp_packet(task, scope, Packet::Context)
    }

    pub fn prepare_change_plan(&self, task: &str, scope: &Scope) -> Result<Value, RuntimeError> {
        self.mcp_packet(task, scope, Packet::Plan)
    }

    fn mcp_packet(
        &self,
        task: &str,
        scope: &Scope,
        kind: Packet<'_>,
    ) -> Result<Value, RuntimeError> {
        let mut result = self.collect_task(task, scope, kind)?;
        if result["semantic"] == "e5" {
            self.stored
                .functions
                .start(&self.stored.graph, &self.state_root);
            result["vector_index"] = self.stored.functions.status();
        }
        Ok(result)
    }

    pub fn prepare_task_context(&self, task: &str, scope: &Scope) -> Result<Value, RuntimeError> {
        self.collect_task(task, scope, Packet::Context)
    }

    fn collect_task(
        &self,
        task: &str,
        scope: &Scope,
        kind: Packet<'_>,
    ) -> Result<Value, RuntimeError> {
        let planning = matches!(kind, Packet::Plan);
        let editing = matches!(kind, Packet::Edit | Packet::Failure(..));
        let diagnostic = matches!(kind, Packet::Failure(..));
        let stored = &*self.stored;
        let mut query = ScopedQuery::for_task(stored, scope, path_in_scope);
        let documents = query.syntax_documents(stored);
        let pool = super::extraction::worker_pool()?;
        let mut roots = if let Packet::Failure(path, start, end) = kind {
            let mut matching: Vec<_> = documents
                .iter()
                .copied()
                .filter(|d| d.path.as_str() == path && d.body_start < end && d.body_end > start)
                .collect();
            matching.sort_by_key(|d| d.search_text.len());
            matching.truncate(1);
            matching
        } else {
            query.matching_symbols(stored, task.trim(), None)
        };
        let mut semantic = "exact";
        // Explicit compound identifiers anchor a request. Ordinary words
        // in prose compete on combined evidence instead of ending the search.
        if !diagnostic && roots.is_empty() {
            let names: BTreeSet<_> = task
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|s| s.contains('_') || identifier_tokens(s).len() > 1)
                .collect();
            for name in names {
                roots.extend(query.matching_symbols(stored, name, None));
            }
        }
        if !diagnostic && roots.is_empty() {
            let index = self
                .stored
                .task_terms
                .get_or_init(|| pool.install(|| TaskIndex::build(&stored.documents)));
            roots = index.select(task, &stored.documents, |path| query.contains_path(path));
            semantic = "lexical";
            if !documents.is_empty()
                && identifier_tokens(task).len() >= 3
                && cgrx_store::code_model_available()
            {
                semantic = match index.hybrid(
                    task,
                    stored,
                    &mut query,
                    &documents,
                    &mut roots,
                    &self.stored.functions,
                ) {
                    Ok(()) => "e5",
                    Err(_) => "unavailable",
                };
            }
        } else {
            roots.sort_by_key(|d| (test_document(d), std::cmp::Reverse(d.qualified_name.len())));
            roots.dedup_by_key(|d| d.node_id);
        }
        let examples = matches!(kind, Packet::Examples);
        let mut reasons = std::collections::BTreeMap::new();
        let mut limited = false;
        if examples {
            roots.retain(|d| examples::implementation(d));
            if semantic == "exact"
                && let Some(anchor) = roots.first().copied()
            {
                let mut shared = BTreeSet::new();
                let mut deps = query
                    .outgoing_arcs(stored, anchor.node_id)
                    .into_iter()
                    .filter(|a| a.kind == cgrx_core::RelationKind::Calls);
                for dep in deps.by_ref().take(16) {
                    shared.extend(
                        query
                            .incoming_arcs(stored, dep.target)
                            .into_iter()
                            .filter(|a| a.kind == cgrx_core::RelationKind::Calls)
                            .map(|a| a.source),
                    );
                }
                (roots, reasons, limited) = examples::rank(anchor, &documents, &shared);
                limited |= deps.next().is_some();
            }
        }
        let mut roots: Vec<_> = roots
            .into_iter()
            .filter(|doc| syntax_document(stored, doc.node_id).is_some())
            .take(MAX_ROOTS + 1)
            .collect();
        let mut truncated = limited || roots.len() > MAX_ROOTS;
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
                    let source: String = code
                        .chars()
                        .take(if planning { 320 } else { 4096 })
                        .collect();
                    let mut row=json!({
                        "symbol":doc.qualified_name, "path":doc.path,
                        "symbol_ref":self.symbol_reference(doc), "source":source,
                        "partial":source.len()<code.len(), "start":if editing {doc.body_start}else{doc.span_start}
                    });
                    if examples{
                        row["basis"]=reasons.get(&doc.node_id).cloned().unwrap_or_else(||json!(semantic));
                    }
                    row
                })
                .collect::<Vec<_>>()
        };
        let neighbors = || {
            let mut callers = Vec::new();
            let mut dependencies = Vec::new();
            let mut tests = Vec::new();
            let mut related = Vec::new();
            let mut seen = BTreeSet::new();
            let mut more = false;
            for (index, root) in roots.iter().enumerate() {
                let mut counts = [0; 3];
                let mut second_hop = BTreeSet::new();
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
                        if planning
                            && *count < 2
                            && arc.kind == cgrx_core::RelationKind::Calls
                            && !test_document(doc)
                        {
                            // One additional caller per branch. Peers calling a
                            // shared dependency are examples, not affected code.
                            for edge in query.incoming_arcs(stored, id) {
                                if edge.kind != cgrx_core::RelationKind::Calls
                                    || edge.source == id
                                    || edge.source == root.node_id
                                {
                                    continue;
                                }
                                if let Some(other) = syntax_document(stored, edge.source)
                                    && query.contains_path(&other.path)
                                    && second_hop.insert((incoming, other.node_id))
                                {
                                    if !incoming && test_document(other) {
                                        continue;
                                    }
                                    let action = if !incoming {
                                        "compare_usage"
                                    } else if test_document(other) {
                                        "run_test"
                                    } else {
                                        "review_indirect_caller"
                                    };
                                    related.push(json!({"definition":index,"action":action,"symbol":other.qualified_name,"path":other.path,
                                        "via":{"symbol":doc.qualified_name,"path":doc.path}}));
                                    break;
                                }
                            }
                        }
                        if !planning
                            && incoming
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
            (
                fair(callers),
                fair(dependencies),
                fair(tests),
                related,
                more,
            )
        };
        let (definitions, (callers, dependencies, tests, related, more)) =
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
        if planning {
            let mut packet = json!({"snapshot":self.snapshot(),"candidates":definitions,"semantic":semantic,
                "status":if roots.is_empty() {"no_match"}else{"review_candidates"},"truncated":truncated});
            let evidence = plan::Evidence {
                callers,
                dependencies,
                tests,
                hints,
                related,
            };
            evidence.populate(&mut packet, stored, &mut query);
            return Ok(packet);
        }
        let mut references = Vec::new();
        if !examples {
            for (index, root) in roots.iter().enumerate() {
                if callers
                    .iter()
                    .any(|row| row["definition"] == index && row["relation"] == "CALLS")
                {
                    continue;
                }
                let name = root
                    .qualified_name
                    .rsplit(['.', ':'])
                    .next()
                    .unwrap_or_default();
                if name.len() < 3 {
                    continue;
                }
                let mut remaining = 2_000_000usize;
                // Scan the defining module before unrelated paths consume the
                // budget. syntax_documents has already enforced path scope.
                // Both the normalized store and its BTreeMap index order paths.
                // Seek into the module without allocating two repository-sized lists.
                let prefix = root.path.rfind('/').map_or("", |end| &root.path[..=end]);
                let start = documents.partition_point(|doc| doc.path.as_str() < prefix);
                let (before, tail) = documents.split_at(start);
                let (module, after) =
                    tail.split_at(tail.partition_point(|doc| doc.path.starts_with(prefix)));
                let direct =
                    |path: &str| path.strip_prefix(prefix).is_some_and(|p| !p.contains('/'));
                let ordered = module
                    .iter()
                    .filter(|doc| direct(&doc.path))
                    .chain(module.iter().filter(|doc| !direct(&doc.path)))
                    .chain(before)
                    .chain(after);
                for doc in ordered.copied() {
                    if remaining == 0 || references.len() == 3 {
                        truncated = true;
                        break;
                    }
                    if doc.node_id == root.node_id
                        || test_document(doc)
                        || doc.qualified_name == root.qualified_name
                    {
                        continue;
                    }
                    let body = if doc.search_text.is_empty() {
                        doc.text.as_str()
                    } else {
                        doc.search_text.as_str()
                    };
                    if body.len() > remaining {
                        truncated = true;
                        continue;
                    }
                    remaining -= body.len();
                    if body.match_indices(name).any(|(i, _)| {
                        let identifier = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
                        !body[..i].ends_with(identifier)
                            && !body[i + name.len()..].starts_with(identifier)
                    }) {
                        references.push(json!({"definition":index,"symbol":doc.qualified_name,"path":doc.path,
                        "start":doc.span_start,"basis":"identifier_only","confidence":"unverified"}));
                    }
                }
            }
        }
        let mut packet = json!({"snapshot":self.snapshot(),"definitions":definitions,"callers":callers,"dependencies":dependencies,
            "tests":tests,"test_hints":hints,"truncated":truncated,"semantic":semantic,
            "vector_index":self.stored.functions.status()});
        if !references.is_empty() {
            packet["reference_hints"] = json!(references);
        }
        Ok(packet)
    }
}
