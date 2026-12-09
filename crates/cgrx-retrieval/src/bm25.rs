use crate::fusion::LaneHit;
use crate::graph::RetrievalDocument;
use crate::identifier::{identifier_tokens, visit_identifier_tokens};
use std::collections::HashMap;
use std::sync::Mutex;

const DEFAULT_CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DOCUMENT_CACHE_BYTES: usize = 256 * 1024;
// Estimated retained allocation, including an allowance for map nodes/keys.
const DOCUMENT_OVERHEAD: usize = 256;
const TERM_OVERHEAD: usize = 128;

#[derive(Debug)]
struct PreparedDocument {
    fingerprint: blake3::Hash,
    length: usize,
    frequencies: HashMap<String, usize>,
    estimated_bytes: usize,
}

#[derive(Debug, Default)]
struct CacheState {
    documents: HashMap<u64, PreparedDocument>,
    estimated_bytes: usize,
}

/// Repository-local, bounded cache of BM25 document tokens, never query results.
///
/// Each use verifies all three text fields with a length-delimited fingerprint.
/// Scores and corpus statistics are always computed from the supplied scope.
/// The budget is an allocation estimate, not an allocator or RSS limit. A full
/// cache or oversized document falls back to streaming tokenization.
#[derive(Debug)]
pub struct Bm25Cache {
    max_bytes: usize,
    state: Mutex<CacheState>,
}

impl Default for Bm25Cache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_BYTES)
    }
}

impl Bm25Cache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            state: Mutex::new(CacheState {
                documents: HashMap::new(),
                estimated_bytes: 0,
            }),
        }
    }

    /// Release terms from the previous repository snapshot.
    pub fn clear(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        *state = CacheState::default();
        self.state.clear_poison();
    }

    fn collect_corpus<D: RetrievalDocument>(
        &self,
        documents: &[D],
        unique_terms: &[String],
        query_index: &HashMap<&str, usize>,
    ) -> CorpusStats {
        let Ok(mut state) = self.state.lock() else {
            return streaming_corpus(documents, unique_terms.len(), query_index);
        };
        let mut token_buffer = String::new();
        let mut total_length = 0_usize;
        let mut document_frequency = vec![0_usize; unique_terms.len()];
        let mut matched = Vec::new();
        let mut scratch_tf = vec![0_usize; unique_terms.len()];

        for (doc_idx, document) in documents.iter().enumerate() {
            let fingerprint = document_fingerprint(document);
            let node_id = document.node_id();
            if state
                .documents
                .get(&node_id)
                .is_some_and(|cached| cached.fingerprint != fingerprint)
            {
                let old = state
                    .documents
                    .remove(&node_id)
                    .expect("present cache entry");
                state.estimated_bytes -= old.estimated_bytes;
            }
            if !state.documents.contains_key(&node_id) {
                let available = self.max_bytes.saturating_sub(state.estimated_bytes);
                if let Some(prepared) = prepare_document(
                    document,
                    fingerprint,
                    available.min(MAX_DOCUMENT_CACHE_BYTES),
                    &mut token_buffer,
                ) {
                    state.estimated_bytes += prepared.estimated_bytes;
                    state.documents.insert(node_id, prepared);
                }
            }
            let length = if let Some(prepared) = state.documents.get(&node_id) {
                let mut any_match = false;
                for (index, term) in unique_terms.iter().enumerate() {
                    let freq = prepared
                        .frequencies
                        .get(term.as_str())
                        .copied()
                        .unwrap_or(0);
                    scratch_tf[index] = freq;
                    if freq > 0 {
                        any_match = true;
                        document_frequency[index] = document_frequency[index].saturating_add(1);
                    }
                }
                if any_match {
                    matched.push(MatchedDocument {
                        doc_idx,
                        length: prepared.length,
                        term_frequency: scratch_tf.clone(),
                    });
                }
                prepared.length
            } else {
                scratch_tf.fill(0);
                let length =
                    count_document_terms(document, query_index, &mut token_buffer, &mut scratch_tf);
                let mut any_match = false;
                for (index, &freq) in scratch_tf.iter().enumerate() {
                    if freq > 0 {
                        any_match = true;
                        document_frequency[index] = document_frequency[index].saturating_add(1);
                    }
                }
                if any_match {
                    matched.push(MatchedDocument {
                        doc_idx,
                        length,
                        term_frequency: scratch_tf.clone(),
                    });
                }
                length
            };
            total_length = total_length.saturating_add(length);
        }
        CorpusStats {
            total_length,
            document_frequency,
            matched,
        }
    }
}

fn document_fingerprint<D: RetrievalDocument>(document: &D) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"cgrx-bm25-document-v1\0");
    for value in [document.qualified_name(), document.path(), document.text()] {
        hasher.update(&(value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    hasher.finalize()
}

fn prepare_document<D: RetrievalDocument>(
    document: &D,
    fingerprint: blake3::Hash,
    max_bytes: usize,
    token_buffer: &mut String,
) -> Option<PreparedDocument> {
    if max_bytes < DOCUMENT_OVERHEAD {
        return None;
    }
    let mut prepared = PreparedDocument {
        fingerprint,
        length: 0,
        frequencies: HashMap::new(),
        estimated_bytes: DOCUMENT_OVERHEAD,
    };
    let mut oversized = false;
    for value in [document.qualified_name(), document.path(), document.text()] {
        visit_identifier_tokens(value, token_buffer, |token| {
            if oversized {
                return;
            }
            prepared.length = prepared.length.saturating_add(1);
            if let Some(frequency) = prepared.frequencies.get_mut(token) {
                *frequency = frequency.saturating_add(1);
            } else {
                let cost = TERM_OVERHEAD.saturating_add(token.len());
                if cost > max_bytes.saturating_sub(prepared.estimated_bytes) {
                    oversized = true;
                    return;
                }
                prepared.estimated_bytes += cost;
                prepared.frequencies.insert(token.to_owned(), 1);
            }
        });
        if oversized {
            return None;
        }
    }
    Some(prepared)
}

struct MatchedDocument {
    doc_idx: usize,
    length: usize,
    term_frequency: Vec<usize>,
}

struct CorpusStats {
    total_length: usize,
    document_frequency: Vec<usize>,
    matched: Vec<MatchedDocument>,
}

pub(crate) fn rank<D: RetrievalDocument>(query: &str, documents: &[D]) -> Vec<LaneHit> {
    rank_with_cache(query, documents, None)
}

pub(crate) fn rank_with_cache<D: RetrievalDocument>(
    query: &str,
    documents: &[D],
    cache: Option<&Bm25Cache>,
) -> Vec<LaneHit> {
    let query_tokens = identifier_tokens(query);
    if query_tokens.is_empty() || documents.is_empty() {
        return Vec::new();
    }

    let mut unique_terms: Vec<String> = Vec::with_capacity(query_tokens.len());
    let mut query_multiplicity: Vec<usize> = Vec::with_capacity(query_tokens.len());
    let mut term_positions: HashMap<String, usize> = HashMap::with_capacity(query_tokens.len());
    for token in &query_tokens {
        if let Some(&idx) = term_positions.get(token) {
            query_multiplicity[idx] += 1;
        } else {
            let idx = unique_terms.len();
            unique_terms.push(token.clone());
            query_multiplicity.push(1);
            term_positions.insert(token.clone(), idx);
        }
    }
    let query_index: HashMap<&str, usize> = unique_terms
        .iter()
        .enumerate()
        .map(|(idx, term)| (term.as_str(), idx))
        .collect();

    let corpus = cache.map_or_else(
        || streaming_corpus(documents, unique_terms.len(), &query_index),
        |cache| cache.collect_corpus(documents, &unique_terms, &query_index),
    );
    if corpus.matched.is_empty() {
        return Vec::new();
    }

    let average_length = (corpus.total_length as f64 / documents.len().max(1) as f64).max(1.0);
    let count = documents.len() as f64;
    let idf: Vec<f64> = corpus
        .document_frequency
        .iter()
        .map(|&freq| {
            let f = freq as f64;
            (1.0 + (count - f + 0.5) / (f + 0.5)).ln()
        })
        .collect();

    let mut hits = Vec::with_capacity(corpus.matched.len());
    for matched_doc in &corpus.matched {
        let norm_len = 1.2 * (1.0 - 0.75 + 0.75 * matched_doc.length as f64 / average_length);
        let mut score = 0.0_f64;
        for (index, &tf) in matched_doc.term_frequency.iter().enumerate() {
            if tf == 0 {
                continue;
            }
            let term_frequency = tf as f64;
            let denominator = term_frequency + norm_len;
            let contribution = idf[index] * (term_frequency * 2.2 / denominator);
            let repeats = query_multiplicity[index];
            for _ in 0..repeats {
                score += contribution;
            }
        }
        if score > 0.0 {
            hits.push(LaneHit {
                node_id: documents[matched_doc.doc_idx].node_id(),
                raw_score: (score * 1_000_000.0).round() as u64,
            });
        }
    }
    hits.sort_by(|left, right| {
        right
            .raw_score
            .cmp(&left.raw_score)
            .then_with(|| left.node_id.cmp(&right.node_id))
    });
    hits
}

fn streaming_corpus<D: RetrievalDocument>(
    documents: &[D],
    term_count: usize,
    query_index: &HashMap<&str, usize>,
) -> CorpusStats {
    let mut token_buffer = String::new();
    let mut total_length = 0_usize;
    let mut document_frequency = vec![0_usize; term_count];
    let mut matched = Vec::new();
    let mut scratch_tf = vec![0_usize; term_count];
    for (doc_idx, document) in documents.iter().enumerate() {
        scratch_tf.fill(0);
        let length =
            count_document_terms(document, query_index, &mut token_buffer, &mut scratch_tf);
        total_length = total_length.saturating_add(length);
        let mut any_match = false;
        for (index, &freq) in scratch_tf.iter().enumerate() {
            if freq > 0 {
                any_match = true;
                document_frequency[index] = document_frequency[index].saturating_add(1);
            }
        }
        if any_match {
            matched.push(MatchedDocument {
                doc_idx,
                length,
                term_frequency: scratch_tf.clone(),
            });
        }
    }
    CorpusStats {
        total_length,
        document_frequency,
        matched,
    }
}

fn count_document_terms<D: RetrievalDocument>(
    document: &D,
    query_index: &HashMap<&str, usize>,
    token_buffer: &mut String,
    term_frequency: &mut [usize],
) -> usize {
    let mut length = 0_usize;
    for value in [document.qualified_name(), document.path(), document.text()] {
        visit_identifier_tokens(value, token_buffer, |token| {
            length = length.saturating_add(1);
            if let Some(&index) = query_index.get(token) {
                term_frequency[index] = term_frequency[index].saturating_add(1);
            }
        });
    }
    length
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{CandidateProvenance, GraphDocument};
    use cgrx_languages::Span;

    fn doc(node_id: u64, name: &str, path: &str, text: &str) -> GraphDocument {
        GraphDocument {
            node_id,
            qualified_name: name.to_string(),
            path: path.to_string(),
            text: text.to_string(),
            span: Span { start: 0, end: 10 },
            provenance: CandidateProvenance::Syntax,
            semantic_fingerprint: None,
        }
    }

    // A document that contains all of the query terms must rank strictly above
    // a document that contains only one of them, and with a higher raw score.
    #[test]
    fn more_query_terms_ranks_above_fewer() {
        let documents = vec![
            doc(1, "alpha", "src/a.rs", "foo bar baz foo bar baz"),
            doc(2, "beta", "src/b.rs", "foo"),
        ];
        let hits = rank("foo bar baz", &documents);
        assert!(!hits.is_empty(), "expected at least one ranked hit");
        assert_eq!(
            hits[0].node_id, 1,
            "document matching all three query terms must rank first"
        );
        assert!(
            hits[0].raw_score > hits[1].raw_score,
            "more matched terms must yield a strictly higher score"
        );
    }

    // For a single query term, a higher term frequency must outrank a lower
    // term frequency.
    #[test]
    fn higher_term_frequency_ranks_above_lower() {
        let documents = vec![
            doc(1, "rep", "src/a.rs", "foo foo foo"),
            doc(2, "once", "src/b.rs", "foo"),
        ];
        let hits = rank("foo", &documents);
        assert_eq!(hits.len(), 2, "both documents should be ranked");
        assert_eq!(
            hits[0].node_id, 1,
            "document with higher term frequency must rank first"
        );
        assert!(
            hits[0].raw_score > hits[1].raw_score,
            "higher term frequency must yield a strictly higher score"
        );
    }

    // No query-term overlap means no hits at all.
    #[test]
    fn no_overlap_yields_no_hits() {
        let documents = vec![doc(1, "alpha", "src/a.rs", "completely unrelated text")];
        let hits = rank("foo bar baz", &documents);
        assert!(
            hits.is_empty(),
            "documents without query terms must not rank"
        );
    }

    #[test]
    fn acronym_queries_retrieve_words_across_name_path_and_body() {
        let documents = vec![
            doc(1, "HTTPRequest", "src/a.rs", "send"),
            doc(2, "handler", "src/http_request.rs", "send"),
            doc(3, "handler", "src/c.rs", "HTTP_REQUEST"),
            doc(4, "MetricsCollector", "src/d.rs", "collect"),
            doc(5, "requester", "src/e.rs", "shipping"),
        ];
        let expected = rank("http request", &documents);
        assert_eq!(
            expected
                .iter()
                .map(|hit| hit.node_id)
                .collect::<std::collections::BTreeSet<_>>(),
            [1, 2, 3].into_iter().collect()
        );
        for query in ["HTTPRequest", "httpRequest", "HTTP_REQUEST"] {
            assert_eq!(rank(query, &documents), expected, "{query}");
        }
    }

    #[test]
    fn unicode_and_version_queries_use_complete_numeric_terms() {
        let documents = vec![
            doc(1, "ОбработатьHTTP2Запрос", "src/a.rs", "send"),
            doc(2, "ОбработатьHTTP12Запрос", "src/b.rs", "send"),
            doc(3, "MetricsCollector", "src/c.rs", "collect"),
        ];
        assert_eq!(
            rank("2", &documents)
                .iter()
                .map(|hit| hit.node_id)
                .collect::<Vec<_>>(),
            [1]
        );
        let hits = rank("обработать http 2 запрос", &documents);
        assert_eq!(hits[0].node_id, 1);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].raw_score > hits[1].raw_score);
        assert_eq!(rank("ОбработатьHTTP2Запрос", &documents), hits);
    }

    #[test]
    fn unicode_expanding_lowercase_retrieves_the_original_identifier() {
        let documents = vec![
            doc(1, "İstanbul", "src/a.rs", "send"),
            doc(2, "Berlin", "src/b.rs", "collect"),
        ];
        let expected = rank("İstanbul", &documents);
        assert_eq!(
            expected.iter().map(|hit| hit.node_id).collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(rank(&"İstanbul".to_lowercase(), &documents), expected);
    }

    #[test]
    fn identifier_tokenization_preserves_stable_tie_order() {
        let mut documents = vec![
            doc(9, "HTTPRequest", "src/a.rs", "send"),
            doc(2, "HTTPRequest", "src/a.rs", "send"),
        ];
        let expected = rank("http request", &documents);
        assert_eq!(
            expected.iter().map(|hit| hit.node_id).collect::<Vec<_>>(),
            [2, 9]
        );
        documents.reverse();
        assert_eq!(rank("HTTPRequest", &documents), expected);
    }

    #[test]
    fn cached_scores_preserve_scope_unicode_duplicates_and_ties() {
        let cache = Bm25Cache::default();
        let mut documents = vec![
            doc(9, "HTTPRequest", "src/a.rs", "http request alpha alpha"),
            doc(2, "HTTPRequest", "src/a.rs", "http request alpha alpha"),
            doc(
                3,
                "ОбработатьHTTP2Запрос",
                "src/b.rs",
                "alpha beta İstanbul",
            ),
            doc(4, "İstanbul", "src/c.rs", "beta beta HTTP_REQUEST"),
            doc(5, "", "", ""),
        ];
        // Warm the full corpus first. Narrow scopes must recompute DF and avgdl.
        rank_with_cache("alpha beta", &documents, Some(&cache));
        for _ in 0..2 {
            for scoped in [
                &documents[..],
                &documents[..2],
                &documents[2..],
                &documents[4..],
                &documents[..0],
            ] {
                for query in [
                    "HTTPRequest",
                    "alpha alpha beta",
                    "ОбработатьHTTP2Запрос",
                    "İstanbul",
                    "missing",
                    "",
                ] {
                    assert_eq!(
                        rank_with_cache(query, scoped, Some(&cache)),
                        rank(query, scoped),
                        "{query}"
                    );
                }
            }
            documents.reverse();
        }
    }

    #[test]
    fn cached_tokens_verify_every_text_field_even_when_node_ids_are_reused() {
        let cache = Bm25Cache::default();
        let mut documents = vec![doc(1, "old_name", "old_path.rs", "old_body")];
        for field in 0..4 {
            for query in [
                "old name path body",
                "new name path body",
                "another repository",
            ] {
                assert_eq!(
                    rank_with_cache(query, &documents, Some(&cache)),
                    rank(query, &documents)
                );
            }
            match field {
                0 => documents[0].qualified_name = "new_name".into(),
                1 => documents[0].path = "new_path.rs".into(),
                2 => documents[0].text = "new_body".into(),
                _ => {}
            }
        }
        let other_repo = [doc(1, "another", "repository.rs", "different")];
        assert_eq!(
            rank_with_cache("another repository", &other_repo, Some(&cache)),
            rank("another repository", &other_repo)
        );
        let left = doc(1, "ab", "c", "d");
        let right = doc(1, "a", "bc", "d");
        assert_ne!(document_fingerprint(&left), document_fingerprint(&right));
    }

    #[test]
    fn full_and_oversized_cache_entries_fall_back_without_changing_scores() {
        let large = (0..3000).map(|i| format!("term{i} ")).collect::<String>();
        let documents = vec![
            doc(1, "target", "a.rs", "alpha beta"),
            doc(2, "large", "b.rs", &large),
            doc(3, "other", "c.rs", "alpha"),
        ];
        for max_bytes in [0, DOCUMENT_OVERHEAD - 1, 1500, DEFAULT_CACHE_BYTES] {
            let mut cache = Bm25Cache::new(max_bytes);
            for _ in 0..2 {
                for query in ["alpha beta", "large term2999", "target", "0"] {
                    assert_eq!(
                        rank_with_cache(query, &documents, Some(&cache)),
                        rank(query, &documents)
                    );
                }
            }
            let state = cache.state.lock().unwrap();
            assert!(state.estimated_bytes <= max_bytes);
            assert!(!state.documents.contains_key(&2));
            drop(state);
            cache.clear();
            assert!(cache.state.lock().unwrap().documents.is_empty());
            assert_eq!(
                rank_with_cache("alpha", &documents, Some(&cache)),
                rank("alpha", &documents)
            );
        }
    }

    #[test]
    fn concurrent_queries_and_poisoned_cache_keep_streaming_results() {
        let documents = vec![
            doc(1, "alpha", "a.rs", "http request"),
            doc(2, "beta", "b.rs", "alpha"),
        ];
        let mut cache = Bm25Cache::default();
        std::thread::scope(|scope| {
            for query in ["alpha", "http request", "beta", "missing"] {
                let cache = &cache;
                let documents = &documents;
                scope.spawn(move || {
                    for _ in 0..16 {
                        assert_eq!(
                            rank_with_cache(query, documents, Some(cache)),
                            rank(query, documents)
                        );
                    }
                });
            }
        });
        let _ = std::panic::catch_unwind(|| {
            let _guard = cache.state.lock().unwrap();
            panic!("simulate interrupted cache preparation");
        });
        assert_eq!(
            rank_with_cache("alpha", &documents, Some(&cache)),
            rank("alpha", &documents)
        );
        cache.clear();
        assert!(!cache.state.is_poisoned());
        assert_eq!(
            rank_with_cache("http", &documents, Some(&cache)),
            rank("http", &documents)
        );
    }
}
