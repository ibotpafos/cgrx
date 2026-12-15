//! Short post-edit review. Only verified edges support caller claims.
use super::super::{
    graph_view::is_test_path,
    scan_helpers::{ScopedQuery, matching_symbols},
};
use super::*;

// A changed declaration prefix warrants inspection, not a breaking-change verdict.
pub(super) fn header(doc: &StoredDocument) -> Option<Hash32> {
    let (prefix, _) = doc.search_text.split_once('{')?;
    let prefix = prefix.trim();
    prefix
        .contains('(')
        .then(|| Hash32(*blake3::hash(prefix.as_bytes()).as_bytes()))
}

pub(super) fn summarize(
    stored: &StoredIndex,
    baseline: &RiskBaseline,
    changed: &BTreeSet<String>,
    current: &BTreeMap<(&str, &str), Vec<&StoredDocument>>,
    findings: &[Value],
    impacts: &[Value],
    limit: usize,
) -> Value {
    // Match by path and name: byte offsets move after unrelated edits.
    let mut previous = BTreeMap::new();
    for old in baseline
        .symbols
        .values()
        .filter(|s| changed.contains(&s.path))
    {
        previous
            .entry((old.path.as_str(), old.symbol.as_str()))
            .and_modify(|v| *v = None)
            .or_insert(Some(old));
    }
    let mut changes = Vec::new();
    let mut truncated = false;
    let mut ambiguous = false;
    // At the symbol cap, a missing counterpart can be outside the scan.
    // Matched definitions still have both sides of the comparison.
    let cap = RuntimeConfig::default().max_documents;
    let baseline_full = baseline.partial && baseline.symbols.len() >= cap;
    let current_full =
        stored.documents.len() > cap && current.values().map(Vec::len).sum::<usize>() >= cap;
    let mut targets = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut add = |path, symbol, kind: &str, contract: Option<bool>| {
        if changes.len() >= limit {
            truncated = true;
            return;
        }
        targets.entry(symbol).or_default().insert(path);
        changes.push(json!({"path":path,"symbol":symbol,"change":kind,"review_contract":contract}));
    };
    for (&(path, symbol), old) in &previous {
        match (old, current.get(&(path, symbol)).map(Vec::as_slice)) {
            (Some(old), Some([doc])) => {
                if old.body_hash != body_hash(doc) {
                    add(
                        path,
                        symbol,
                        "modified",
                        old.header.zip(header(doc)).map(|(a, b)| a != b),
                    );
                }
            }
            (_, None) if !current_full => add(path, symbol, "removed", Some(true)),
            _ => ambiguous = true,
        }
    }
    for file in changed {
        for (&(path, symbol), docs) in current.range((file.as_str(), "")..) {
            if path != file {
                break;
            }
            if previous.contains_key(&(path, symbol)) {
                continue;
            }
            if docs.len() == 1 && !baseline_full {
                add(path, symbol, "added", None);
            } else {
                ambiguous = true;
            }
        }
    }
    let warnings: Vec<_> = findings
        .iter()
        .map(|f| {
            json!({
                "rule":f["rule"],"path":f["path"],"line":f["line"],"caller":f["caller"],
                "target":f["removed_target"],"action":"check_resolution"
            })
        })
        .collect();
    let mut consumers = Vec::new();
    let mut tests = BTreeMap::new();
    let mut proven = BTreeSet::new();
    for row in impacts {
        let path = row["path"].as_str().unwrap();
        let symbol = row["changed_target"]["symbol"].as_str().unwrap();
        proven.insert((path, symbol));
        if is_test_path(path) {
            tests.insert(path, "call");
        } else {
            consumers.push(json!({"path":path,"line":row["line"],"caller":row["caller"]["symbol"],
                "target":row["changed_target"],"basis":"call","file_changed":changed.contains(path)}));
        }
    }
    let mut stems = BTreeSet::new();
    let mut siblings = BTreeSet::new();
    for path in changed {
        if is_test_path(path) {
            if stored.path_hashes.contains_key(path) {
                tests.entry(path).or_insert("changed_test");
            }
        } else if let Some((stem, _)) = path.rsplit('/').next().unwrap().rsplit_once('.') {
            stems.insert(stem);
            siblings.insert((Path::new(path).parent(), stem));
        }
    }
    // A generic export (for example POST in many route files) cannot
    // identify the source module of a name-only import.
    targets.retain(|symbol, paths| {
        let matches = matching_symbols(stored, symbol, None);
        let unique = paths.len() == 1
            && (matches.is_empty()
                || (matches.len() == 1 && paths.contains(matches[0].path.as_str())));
        ambiguous |= !unique;
        unique
    });
    if !targets.is_empty() {
        let scope = Scope {
            include: vec![],
            exclude: vec![],
            relation_kinds: vec![RelationKind::Imports],
            max_depth: 1,
        };
        let mut query = ScopedQuery::for_task(stored, &scope, path_in_scope);
        for doc in query.import_documents(stored) {
            let path = doc.path.as_str();
            let symbol = doc.qualified_name.as_str();
            let Some(paths) = targets.get(symbol) else {
                continue;
            };
            if paths.contains(path) || !proven.insert((path, symbol)) {
                continue;
            }
            if is_test_path(path) {
                tests.entry(path).or_insert("import_name");
            } else if consumers.len() < limit {
                consumers.push(json!({"path":path,"symbol":symbol,"basis":"import_name","file_changed":changed.contains(path)}));
            } else {
                truncated = true;
            }
        }
    }
    for path in stored.path_hashes.keys() {
        let filename = path.rsplit('/').next().unwrap();
        if let Some((stem, _)) = filename
            .split_once(".test.")
            .or_else(|| filename.split_once(".spec."))
            && ((stem.contains(['-', '_']) && stems.contains(stem))
                || siblings.contains(&(Path::new(path).parent(), stem))
                || stem
                    .rsplit_once('.')
                    .is_some_and(|(base, _)| siblings.contains(&(Path::new(path).parent(), base))))
        {
            tests.entry(path).or_insert("filename");
        }
    }
    truncated |= tests.len() > limit;
    let mut tests: Vec<_> = tests
        .into_iter()
        .map(|(path, basis)| (basis, path))
        .collect();
    tests.sort_unstable();
    json!({"changes":changes,"warnings":warnings,"consumers":consumers,
        "tests":tests.iter().take(limit).map(|(basis,path)|json!({"path":path,"basis":basis})).collect::<Vec<_>>(),
        "ambiguous_symbols":ambiguous,"truncated":truncated,
        "limitations":"Review candidates only. Import and filename hints do not prove calls. Tests not run."})
}
