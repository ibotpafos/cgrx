//! Bounded E5 retrieval. Only local symbol summaries enter the model.
use super::{
    StoredDocument, StoredIndex,
    orient_helpers::stem_lexical_term,
    scan_helpers::{ScopedQuery, syntax_document},
    task_terms::{TaskIndex, russian_alias, test_document, vocabulary},
};
use cgrx_core::Scope;
use cgrx_retrieval::identifier_tokens;
use std::{
    collections::{BTreeSet, HashMap},
    io,
    sync::Mutex,
};

const LIMIT: usize = 32;
const CACHE_LIMIT: usize = 1024;
#[derive(Default)]
pub(super) struct Vectors(Mutex<HashMap<(bool, blake3::Hash), Vec<f32>>>);

impl Vectors {
    // Separate query and passage namespaces. Never retain raw user text.
    fn get(
        &self,
        texts: &[String],
        query: bool,
        functions: &super::task_vectors::Functions,
    ) -> io::Result<Vec<Vec<f32>>> {
        let keys: Vec<_> = texts
            .iter()
            .map(|t| (query, blake3::hash(t.as_bytes())))
            .collect();
        let mut cache = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() + texts.len() > CACHE_LIMIT {
            cache.clear();
        }
        // Avoid re-embedding indexed candidates after term postings are rebuilt.
        if !query {
            for key in &keys {
                if let std::collections::hash_map::Entry::Vacant(slot) = cache.entry(*key)
                    && let Some(row) = functions.cached(&key.1)
                {
                    slot.insert(row);
                }
            }
        }
        let missing: Vec<_> = keys
            .iter()
            .zip(texts)
            .filter(|(k, _)| !cache.contains_key(*k))
            .collect();
        if !missing.is_empty() {
            let batch: Vec<_> = missing.iter().map(|(_, t)| (*t).clone()).collect();
            let vectors = cgrx_store::code_embeddings(&batch, query)?;
            cache.extend(missing.into_iter().map(|(k, _)| *k).zip(vectors));
        }
        Ok(keys.iter().map(|k| cache[k].clone()).collect())
    }
}

// FastEmbed normalizes E5 vectors, so their dot product is cosine similarity.
pub(super) fn cosine(query: &[f32], passage: &[f32]) -> f32 {
    query.iter().zip(passage).map(|(x, y)| x * y).sum()
}

pub(super) fn passage(doc: &StoredDocument) -> String {
    let file = doc.path.rsplit('/').next().unwrap_or_default();
    let stem = file.split('.').next().unwrap_or_default();
    let mut words = identifier_tokens(&doc.qualified_name);
    for term in identifier_tokens(stem) {
        if !words.contains(&term) {
            words.push(term);
        }
    }
    // Include local evidence even when a name like "handle" is ambiguous.
    // Bound the text before tokenization and omit repeated language keywords.
    let prefix: String = doc.search_text.chars().take(480).collect();
    let max = words.len() + 10;
    for word in identifier_tokens(&prefix) {
        if word.chars().count() >= 4
            && !matches!(
                word.as_str(),
                "function"
                    | "export"
                    | "async"
                    | "return"
                    | "const"
                    | "string"
                    | "number"
                    | "this"
                    | "await"
                    | "public"
                    | "class"
                    | "void"
                    | "type"
                    | "interface"
                    | "import"
                    | "from"
                    | "null"
                    | "true"
                    | "false"
                    | "func"
                    | "error"
            )
            && !words.contains(&word)
        {
            words.push(word);
            if words.len() >= max {
                break;
            }
        }
    }
    words.join(" ").chars().take(180).collect()
}

impl TaskIndex {
    pub(super) fn hybrid<'a, F: FnMut(&str, &Scope) -> bool>(
        &self,
        task: &str,
        stored: &'a StoredIndex,
        scope: &mut ScopedQuery<'a, F>,
        documents: &[&'a StoredDocument],
        roots: &mut Vec<&'a StoredDocument>,
        functions: &super::task_vectors::Functions,
    ) -> io::Result<()> {
        let tokens = identifier_tokens(task);
        // In multilingual prose a literal API or product name is a
        // stronger signal than a translated topic such as "check".
        let anchors: BTreeSet<_> = tokens
            .iter()
            .filter(|s| s.len() >= 3 && s.is_ascii())
            .map(|s| stem_lexical_term(s))
            .collect();
        let mixed = !anchors.is_empty() && tokens.iter().any(|s| !s.is_ascii());
        let mut queries = vec![task.to_owned()];
        if documents.len() > LIMIT {
            // A known alias already contributes one concept. A second
            // translation of that word would reward redundant identifiers.
            queries.extend(
                tokens
                    .iter()
                    .filter(|s| {
                        !s.is_ascii() && s.chars().count() >= 5 && russian_alias(s).is_none()
                    })
                    .take(12)
                    .cloned(),
            );
        }
        let vectors = self.vectors.get(&queries, true, functions)?;
        let q = &vectors[0];
        let mut candidates = Vec::new();
        let mut seen = BTreeSet::new();
        let mut linked = BTreeSet::new();
        let mut add = |d: &'a StoredDocument| {
            if seen.len() < LIMIT
                && syntax_document(stored, d.node_id).is_some()
                && seen.insert(d.node_id)
            {
                candidates.push(d);
            }
        };
        let mut extras = Vec::new();
        let mut concepts: BTreeSet<_> = tokens
            .iter()
            .map(String::as_str)
            .chain(tokens.iter().filter_map(|s| russian_alias(s)))
            .map(stem_lexical_term)
            .collect();
        let project_words;
        if documents.len() <= LIMIT {
            documents.iter().copied().for_each(&mut add);
        } else {
            // Recover vocabulary from the full utterance and high-confidence
            // individual words before ranking a second set of scoped postings.
            let words = vocabulary();
            let topics = self.vectors.get(&words, false, functions)?;
            project_words = functions.project_words(&queries, &vectors);
            let mut expansion: BTreeSet<_> = project_words.iter().map(String::as_str).collect();
            concepts.extend(project_words.iter().map(|s| stem_lexical_term(s)));
            let hints = task_hints(&tokens);
            expansion.extend(hints.iter().copied());
            concepts.extend(hints);
            for (i, vector) in vectors.iter().enumerate() {
                let scores = topics.iter().map(|topic| cosine(vector, topic));
                let mut terms: Vec<_> = words.iter().zip(scores).collect();
                terms.sort_by(|a, b| b.1.total_cmp(&a.1));
                for (term, sim) in terms.into_iter().take(2) {
                    if (i == 0 && sim >= 0.81) || sim >= 0.855 {
                        expansion.insert(term.as_str());
                    }
                }
            }
            let expanded = format!(
                "{task} {}",
                expansion.into_iter().collect::<Vec<_>>().join(" ")
            );
            extras = self.select(&expanded, &stored.documents, |p| scope.contains_path(p));
            roots.iter().copied().take(12).for_each(&mut add);
            extras.iter().copied().take(14).for_each(&mut add);
        }
        // Check both search lists and both directions, so a busy
        // caller cannot crowd out every other definition's dependencies.
        let mut visited = BTreeSet::new();
        for seed in roots.iter().take(5).chain(extras.iter().take(5)) {
            if !visited.insert(seed.node_id) {
                continue;
            }
            for (incoming, arcs) in [
                (true, scope.incoming_arcs(stored, seed.node_id)),
                (false, scope.outgoing_arcs(stored, seed.node_id)),
            ] {
                for arc in arcs {
                    let id = if incoming { arc.source } else { arc.target };
                    if let Some(d) = syntax_document(stored, id)
                        && scope.contains_path(&d.path)
                        && !test_document(d)
                        && id != seed.node_id
                    {
                        linked.insert(seed.node_id);
                        linked.insert(id);
                        add(d);
                        break;
                    }
                }
            }
        }
        let descriptions: Vec<_> = candidates.iter().map(|d| passage(d)).collect();
        let scores = self
            .vectors
            .get(&descriptions, false, functions)?
            .into_iter()
            .map(|v| cosine(q, &v));
        let mut order: Vec<_> = candidates.into_iter().zip(scores).collect();
        let dense = if documents.len() > LIMIT {
            functions.nearest(documents, q)
        } else {
            Vec::new()
        };
        for &(doc, score) in &dense {
            if seen.insert(doc.node_id) {
                order.push((doc, score));
            }
        }
        order.sort_by(|a, b| b.1.total_cmp(&a.1));
        // Reciprocal ranks keep scale differences between E5 and lexical
        // scores from deciding the result. Prefer graph-supported matches.
        let mut fused: Vec<_> = order
            .into_iter()
            .enumerate()
            .map(|(i, (d, _))| {
                let rank = |docs: &[&StoredDocument]| {
                    docs.iter()
                        .take(LIMIT)
                        .position(|r| r.node_id == d.node_id)
                        .map_or(0.0, |p| 1.0 / (4 + p) as f32)
                };
                let graph = if linked.contains(&d.node_id) {
                    0.065
                } else {
                    0.0
                };
                let global = dense
                    .iter()
                    .position(|(r, _)| r.node_id == d.node_id)
                    .map_or(0.0, |p| 0.55 / (1 + p) as f32);
                let words = identifier_tokens(&d.qualified_name);
                let name: BTreeSet<_> = words.iter().map(|s| stem_lexical_term(s)).collect();
                let matches = name.intersection(&concepts).count();
                let anchor = if mixed && !anchors.is_disjoint(&name) {
                    0.6
                } else {
                    0.0
                };
                // One nearest neighbor can be unrelated in a large corpus.
                // Reward independent matches in the same identifier across lists.
                let coverage = if matches >= 2 {
                    0.36 * (matches - 1).min(4) as f32 + 0.48 * matches as f32 / name.len() as f32
                } else {
                    0.0
                };
                let score = rank(roots)
                    + 1.4 * rank(&extras)
                    + 0.4 / (4 + i) as f32
                    + graph
                    + global
                    + anchor
                    + coverage;
                (d, score)
            })
            .collect();
        fused.sort_by(|a, b| {
            test_document(a.0)
                .cmp(&test_document(b.0))
                .then_with(|| b.1.total_cmp(&a.1))
        });
        // A strong literal match that survived fusion should not lose
        // its lead to an inferred term absent from the user's request.
        if let Some(first) = roots.first()
            && let Some(pos) = fused
                .iter()
                .take(super::task_context::MAX_ROOTS)
                .position(|(d, _)| d.node_id == first.node_id)
            && pos > 0
            && !test_document(first)
        {
            let terms: BTreeSet<_> = tokens
                .iter()
                .map(String::as_str)
                .chain(tokens.iter().filter_map(|s| russian_alias(s)))
                .collect();
            let name: BTreeSet<_> = identifier_tokens(&first.qualified_name)
                .into_iter()
                .collect();
            if name.iter().all(|s| terms.contains(s.as_str())) && name.len() >= 2 {
                fused[..=pos].rotate_right(1);
            }
        }
        *roots = fused.into_iter().map(|(d, _)| d).collect();
        Ok(())
    }
}

// Common phrases whose code meaning is lost when translated one word at a time.
fn task_hints(tokens: &[String]) -> Vec<&'static str> {
    let mut hints = Vec::new();
    if tokens
        .iter()
        .any(|t| t == "откуда" || t.starts_with("получа") || t.starts_with("собира"))
    {
        hints.extend(["load", "fetch"]);
    }
    if tokens.iter().any(|t| t.starts_with("ошиб")) {
        hints.push("failure");
    }
    for pair in tokens.windows(2) {
        match (pair[0].as_str(), pair[1].as_str()) {
            ("реальном", "времени") | ("реального", "времени") => {
                hints.push("live")
            }
            ("время" | "времени", "ожидания") => {
                hints.extend(["timeout", "deadline"])
            }
            _ => {}
        }
    }
    hints
}
