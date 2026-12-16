use super::*;
use crate::runtime::{StoredDocument, refactors};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn implementation(doc: &StoredDocument) -> bool {
    !test_document(doc) && !doc.search_text.is_empty() && doc.search_text.contains('(')
}

// Compare structure only for a bounded shortlist. Sharing a directory or a
// generic name alone is insufficient to identify an implementation pattern.
pub(super) fn rank<'a>(
    anchor: &StoredDocument,
    docs: &[&'a StoredDocument],
    shared: &BTreeSet<u64>,
) -> (Vec<&'a StoredDocument>, BTreeMap<u64, Value>, bool) {
    let name = identifier_tokens(&anchor.qualified_name);
    let ext = Path::new(anchor.path.as_str()).extension();
    let mut candidates = Vec::new();
    for &d in docs {
        if d.node_id == anchor.node_id
            || !implementation(d)
            || Path::new(d.path.as_str()).extension() != ext
        {
            continue;
        }
        let same = d.path == anchor.path;
        let exact = anchor.semantic_fingerprint.is_some()
            && d.semantic_fingerprint == anchor.semantic_fingerprint;
        let common = shared.contains(&d.node_id);
        let overlap = identifier_tokens(&d.qualified_name)
            .iter()
            .filter(|t| t.len() >= 3 && name.contains(t))
            .count();
        if same || exact || common || overlap >= 2 {
            let score = 2000 * usize::from(exact)
                + 500 * usize::from(common)
                + 100 * usize::from(same)
                + 100 * overlap.min(5);
            candidates.push((score, d, exact, common, overlap));
        }
    }
    candidates.sort_by_key(|r| std::cmp::Reverse(r.0));
    let limited = candidates.len() > 48;
    let mut reasons = BTreeMap::new();
    let mut ranked = Vec::new();
    fn prefix(text: &str) -> &str {
        &text[..text.char_indices().nth(4096).map_or(text.len(), |(i, _)| i)]
    }
    let shape = refactors::example_scorer(prefix(&anchor.search_text));
    for (score, d, exact, common, overlap) in candidates.into_iter().take(48) {
        let similarity = shape(prefix(&d.search_text));
        if !exact && !common && overlap < 2 && similarity < 180 {
            continue;
        }
        reasons.insert(
            d.node_id,
            json!({"anchor":anchor.qualified_name,"anchor_path":anchor.path,
            "same_file":d.path==anchor.path,"same_body":exact,"shared_callee":common,
            "name_terms":overlap,"shingles_per_mille":similarity}),
        );
        ranked.push((score + usize::from(similarity), d));
    }
    ranked.sort_by_key(|r| std::cmp::Reverse(r.0));
    (
        ranked.into_iter().map(|(_, d)| d).collect(),
        reasons,
        limited,
    )
}
