//! Git boundary detection, untracked source collection, and index normalization.
//!
//! These functions handle git boundary detection, untracked directory expansion,
//! source collection, watch scan paths, index normalization, and qualified call
//! gap refreshing.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use cgrx_cgcr::CoverageMetadata;
use cgrx_core::{Hash32, Scope};
use cgrx_languages::pack_for_path;

use super::SourceFingerprint;
use super::arc_resolution::rebuild_arcs_with_cargo;
use super::coverage_for_scope_with_matcher;
use super::ts_helpers::source_fingerprint;
use super::{
    RuntimeError, StoredArc, StoredDocument, StoredIndex, UntrackedScanCache, path_in_scope,
};

#[allow(dead_code)]
const UNTRACKED_SCAN_ENTRY_LIMIT: usize = 8192;
const UNTRACKED_OPEN_DIRECTORY_LIMIT: usize = 32;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct QueryIndex {
    ready: bool,
    document_indices_by_path: BTreeMap<super::stored_text::StoredText, Vec<usize>>,
    import_document_indices_by_path: BTreeMap<super::stored_text::StoredText, Vec<usize>>,
    syntax_documents_by_node: BTreeMap<u64, Vec<usize>>,
    syntax_documents_by_name: BTreeMap<super::stored_text::StoredText, Vec<usize>>,
    syntax_documents_by_folded_name: BTreeMap<String, Vec<usize>>,
    syntax_document_indices_by_path: BTreeMap<super::stored_text::StoredText, Vec<usize>>,
    arc_indices_by_evidence_path: BTreeMap<String, Vec<usize>>,
    definitive_arc_indices: Vec<usize>,
    incoming_definitive_arcs: BTreeMap<u64, Vec<usize>>,
    outgoing_definitive_arcs: BTreeMap<u64, Vec<usize>>,
}

pub(super) fn rebuild_query_index(stored: &mut StoredIndex) {
    let mut document_indices_by_path =
        BTreeMap::<super::stored_text::StoredText, Vec<usize>>::new();
    let mut import_document_indices_by_path =
        BTreeMap::<super::stored_text::StoredText, Vec<usize>>::new();
    let mut syntax_documents_by_node = BTreeMap::<u64, Vec<usize>>::new();
    let mut syntax_documents_by_name =
        BTreeMap::<super::stored_text::StoredText, Vec<usize>>::new();
    let mut syntax_documents_by_folded_name = BTreeMap::<String, Vec<usize>>::new();
    let mut syntax_document_indices_by_path =
        BTreeMap::<super::stored_text::StoredText, Vec<usize>>::new();
    let mut live_nodes = BTreeSet::new();
    for (index, document) in stored.documents.iter().enumerate() {
        document_indices_by_path
            .entry(document.path.clone())
            .or_default()
            .push(index);
        if document.provenance != "SYNTAX" {
            if named_import_document(document) {
                import_document_indices_by_path
                    .entry(document.path.clone())
                    .or_default()
                    .push(index);
                live_nodes.insert(document.node_id);
            }
            continue;
        }
        syntax_documents_by_node
            .entry(document.node_id)
            .or_default()
            .push(index);
        syntax_documents_by_name
            .entry(document.qualified_name.clone())
            .or_default()
            .push(index);
        syntax_documents_by_folded_name
            .entry(document.qualified_name.to_lowercase())
            .or_default()
            .push(index);
        syntax_document_indices_by_path
            .entry(document.path.clone())
            .or_default()
            .push(index);
        live_nodes.insert(document.node_id);
    }
    let mut arc_indices_by_evidence_path = BTreeMap::<&str, Vec<usize>>::new();
    let mut definitive_arc_indices = Vec::new();
    let mut incoming_definitive_arcs = BTreeMap::<u64, Vec<usize>>::new();
    let mut outgoing_definitive_arcs = BTreeMap::<u64, Vec<usize>>::new();
    for (index, arc) in stored.arcs.iter().enumerate() {
        let Some(evidence) = arc.evidence.as_ref() else {
            continue;
        };
        arc_indices_by_evidence_path
            .entry(&evidence.path)
            .or_default()
            .push(index);
        if live_nodes.contains(&arc.source)
            && live_nodes.contains(&arc.target)
            && evidence.is_definitive()
            && stored.path_hashes.get(&evidence.path) == Some(&evidence.source_hash)
        {
            definitive_arc_indices.push(index);
            incoming_definitive_arcs
                .entry(arc.target)
                .or_default()
                .push(index);
            outgoing_definitive_arcs
                .entry(arc.source)
                .or_default()
                .push(index);
        }
    }
    stored.query_index = QueryIndex {
        ready: true,
        document_indices_by_path,
        import_document_indices_by_path,
        syntax_documents_by_node,
        syntax_documents_by_name,
        syntax_documents_by_folded_name,
        syntax_document_indices_by_path,
        arc_indices_by_evidence_path: arc_indices_by_evidence_path
            .into_iter()
            .map(|(path, indices)| (path.to_owned(), indices))
            .collect(),
        definitive_arc_indices,
        incoming_definitive_arcs,
        outgoing_definitive_arcs,
    };
}

pub(super) fn rebase_arc_evidence(stored: &mut StoredIndex, paths: &BTreeSet<String>) {
    for path in paths {
        let hash = stored.path_hashes[path];
        if let Some(indices) = stored.query_index.arc_indices_by_evidence_path.get(path) {
            for &index in indices {
                stored.arcs[index].evidence.as_mut().unwrap().source_hash = hash;
            }
        }
    }
}

fn named_import_document(document: &StoredDocument) -> bool {
    document.provenance == "IMPORTS"
        && document
            .semantic_tags
            .iter()
            .any(|tag| matches!(tag.as_str(), "TS_IMPORT_BINDING" | "PY_IMPORT_BINDING"))
}

pub(super) fn crosses_nested_git_boundary(
    root: &Path,
    relative: &Path,
    cache: &mut BTreeMap<PathBuf, bool>,
) -> bool {
    let Some(parent) = relative.parent() else {
        return false;
    };
    let mut prefix = PathBuf::new();
    for component in parent.components() {
        let std::path::Component::Normal(component) = component else {
            return true;
        };
        prefix.push(component);
        let boundary = *cache
            .entry(prefix.clone())
            .or_insert_with(|| root.join(&prefix).join(".git").exists());
        if boundary {
            return true;
        }
    }
    false
}

pub(super) fn expand_untracked_directories(
    root: &Path,
    discovered: BTreeSet<String>,
) -> Result<UntrackedScanCache, RuntimeError> {
    expand_untracked_with_budget(root, discovered, UNTRACKED_SCAN_ENTRY_LIMIT)
}

enum UntrackedScanWork {
    Directory(PathBuf),
    Entries(fs::ReadDir),
}

fn expand_untracked_with_budget(
    root: &Path,
    discovered: BTreeSet<String>,
    mut remaining: usize,
) -> Result<UntrackedScanCache, RuntimeError> {
    let mut expanded = BTreeSet::new();
    let mut watched_metadata = BTreeMap::new();
    watch_scan_path(root, Path::new(".gitignore"), &mut watched_metadata)?;
    let mut ignored = GitIgnoreMatcher::spawn(root)?;
    let mut pending = VecDeque::new();
    let mut deferred = VecDeque::new();
    let mut open_directories = 0;
    let mut truncated = false;
    for relative in &discovered {
        let absolute = root.join(relative);
        if fs::symlink_metadata(&absolute).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            expanded.insert(relative.clone());
            continue;
        }
        if absolute.is_dir() {
            pending.push_back(UntrackedScanWork::Directory(absolute));
        } else {
            expanded.insert(relative.clone());
        }
    }
    // Share the same hard entry budget across directories. A generated tree
    // must not consume it before sibling source directories get a turn.
    while let Some(work) = pending.pop_front() {
        if remaining == 0 {
            truncated = true;
            break;
        }
        let mut entries = match work {
            UntrackedScanWork::Directory(directory) => {
                if open_directories == UNTRACKED_OPEN_DIRECTORY_LIMIT {
                    deferred.push_back(directory);
                    continue;
                }
                if let Some(entries) =
                    open_untracked_directory(root, &directory, &mut watched_metadata)?
                {
                    open_directories += 1;
                    pending.push_back(UntrackedScanWork::Entries(entries));
                } else if let Some(directory) = deferred.pop_front() {
                    pending.push_front(UntrackedScanWork::Directory(directory));
                }
                continue;
            }
            UntrackedScanWork::Entries(entries) => entries,
        };
        let Some(entry) = entries.next() else {
            drop(entries);
            open_directories -= 1;
            if let Some(directory) = deferred.pop_front() {
                pending.push_front(UntrackedScanWork::Directory(directory));
            }
            continue;
        };
        remaining -= 1;
        // Keep enumeration lazy: materializing/sorting the full directory
        // would bypass the budget before a single entry had been charged.
        pending.push_back(UntrackedScanWork::Entries(entries));
        let entry = entry.map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
        let file_type = entry
            .file_type()
            .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .map_err(|error| RuntimeError::new("path", error.to_string()))?;
        let portable = relative
            .to_str()
            .ok_or_else(|| RuntimeError::new("path", "source path is not UTF-8"))?
            .replace('\\', "/");
        if entry.file_name() == ".gitignore" {
            watch_scan_path(root, relative, &mut watched_metadata)?;
        }
        if ignored.is_ignored(&portable)? {
            continue;
        }
        if file_type.is_dir() {
            pending.push_back(UntrackedScanWork::Directory(path));
        } else if file_type.is_file()
            && (pack_for_path(relative).is_some()
                || relative
                    .file_name()
                    .is_some_and(|name| name == "go.mod" || name == "Cargo.toml"))
        {
            expanded.insert(portable);
        }
    }
    ignored.finish()?;
    Ok(UntrackedScanCache {
        analysis: None,
        discovered,
        expanded,
        watched_metadata,
        truncated,
    })
}

fn open_untracked_directory(
    root: &Path,
    directory: &Path,
    watched_metadata: &mut BTreeMap<String, SourceFingerprint>,
) -> Result<Option<fs::ReadDir>, RuntimeError> {
    let relative_directory = directory
        .strip_prefix(root)
        .map_err(|error| RuntimeError::new("path", error.to_string()))?;
    watch_scan_path(root, relative_directory, watched_metadata)?;
    if directory.join(".git").exists() {
        return Ok(None);
    }
    // The bounded prefix follows filesystem order; the final set stays sorted.
    fs::read_dir(directory)
        .map(Some)
        .map_err(|error| RuntimeError::new("source_read", error.to_string()))
}

#[cfg(test)]
mod untracked_scan_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "cgrx-untracked-{}-{nonce}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            assert!(
                Command::new("git")
                    .args(["init", "-q"])
                    .current_dir(&root)
                    .status()
                    .unwrap()
                    .success()
            );
            Self(root)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn generated_entries_cannot_starve_sibling_sources_within_the_same_budget() {
        let f = Fixture::new();
        fs::create_dir(f.0.join("artifacts")).unwrap();
        fs::create_dir(f.0.join("src")).unwrap();
        for index in 0..20 {
            fs::write(f.0.join(format!("artifacts/{index:02}.json")), "{}").unwrap();
        }
        fs::write(f.0.join("src/main.cpp"), "void target() {}\n").unwrap();
        let discovered = BTreeSet::from(["artifacts/".to_owned(), "src/".to_owned()]);
        let small = expand_untracked_with_budget(&f.0, discovered.clone(), 3).unwrap();
        assert_eq!(small.expanded, BTreeSet::from(["src/main.cpp".to_owned()]));
        assert!(
            small.truncated,
            "unvisited artifacts remain explicitly partial"
        );
        assert!(small.is_valid(&f.0, &discovered));
        let complete = expand_untracked_with_budget(&f.0, discovered, 64).unwrap();
        assert_eq!(complete.expanded, small.expanded);
        assert!(!complete.truncated);
    }

    #[test]
    fn more_directories_than_open_limit_are_deferred_without_losing_sources() {
        let f = Fixture::new();
        let mut discovered = BTreeSet::new();
        let mut expected = BTreeSet::new();
        for index in 0..UNTRACKED_OPEN_DIRECTORY_LIMIT * 3 {
            let directory = format!("dir-{index:03}");
            fs::create_dir(f.0.join(&directory)).unwrap();
            let source = format!("{directory}/main.cpp");
            fs::write(f.0.join(&source), "void target() {}\n").unwrap();
            discovered.insert(format!("{directory}/"));
            expected.insert(source);
        }
        let scanned = expand_untracked_with_budget(&f.0, discovered, 512).unwrap();
        assert_eq!(scanned.expanded, expected);
        assert!(
            !scanned.truncated,
            "the handle cap must defer rather than omit directories"
        );
    }

    #[test]
    fn skipped_nested_repositories_cannot_strand_deferred_sources() {
        let f = Fixture::new();
        let mut discovered = BTreeSet::new();
        for index in 0..UNTRACKED_OPEN_DIRECTORY_LIMIT {
            let directory = format!("a-empty-{index:03}");
            fs::create_dir(f.0.join(&directory)).unwrap();
            discovered.insert(format!("{directory}/"));
        }
        for index in 0..UNTRACKED_OPEN_DIRECTORY_LIMIT * 3 {
            let directory = format!("b-nested-{index:03}");
            fs::create_dir_all(f.0.join(&directory).join(".git")).unwrap();
            discovered.insert(format!("{directory}/"));
        }
        fs::create_dir(f.0.join("z-src")).unwrap();
        fs::write(f.0.join("z-src/main.cpp"), "void target() {}\n").unwrap();
        discovered.insert("z-src/".to_owned());
        let scanned = expand_untracked_with_budget(&f.0, discovered, 512).unwrap();
        assert_eq!(
            scanned.expanded,
            BTreeSet::from(["z-src/main.cpp".to_owned()])
        );
        assert!(!scanned.truncated);
    }

    #[test]
    fn fair_scan_preserves_ignore_symlink_and_nested_repository_boundaries() {
        let f = Fixture::new();
        fs::create_dir(f.0.join("src")).unwrap();
        fs::write(f.0.join("src/main.cpp"), "void target() {}\n").unwrap();
        fs::write(f.0.join("src/ignored.cpp"), "void ignored() {}\n").unwrap();
        fs::write(f.0.join(".gitignore"), "src/ignored.cpp\n").unwrap();
        fs::create_dir_all(f.0.join("src/nested/.git")).unwrap();
        fs::write(f.0.join("src/nested/child.cpp"), "void child() {}\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("main.cpp", f.0.join("src/alias.cpp")).unwrap();
        let scanned =
            expand_untracked_with_budget(&f.0, BTreeSet::from(["src/".to_owned()]), 64).unwrap();
        assert_eq!(
            scanned.expanded,
            BTreeSet::from(["src/main.cpp".to_owned()])
        );
        assert!(!scanned.truncated);
        fs::write(f.0.join(".gitignore"), "src/main.cpp\n").unwrap();
        assert!(!scanned.is_valid(&f.0, &scanned.discovered));
    }
}

pub(super) fn watch_scan_path(
    root: &Path,
    relative: &Path,
    watched: &mut BTreeMap<String, SourceFingerprint>,
) -> Result<(), RuntimeError> {
    let absolute = root.join(relative);
    let Ok(metadata) = fs::metadata(&absolute) else {
        return Ok(());
    };
    let portable = relative
        .to_str()
        .ok_or_else(|| RuntimeError::new("path", "source path is not UTF-8"))?
        .replace('\\', "/");
    watched.insert(portable, source_fingerprint(&metadata));
    Ok(())
}

#[allow(dead_code)]
pub(super) struct GitIgnoreMatcher {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl GitIgnoreMatcher {
    fn spawn(root: &Path) -> Result<Self, RuntimeError> {
        let mut child = Command::new(crate::git_executable())
            .args(["check-ignore", "-z", "-v", "-n", "--stdin"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| RuntimeError::new("git", error.to_string()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RuntimeError::new("git", "git check-ignore stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RuntimeError::new("git", "git check-ignore stdout unavailable"))?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
        })
    }

    fn is_ignored(&mut self, path: &str) -> Result<bool, RuntimeError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| RuntimeError::new("git", "git check-ignore stdin unavailable"))?;
        stdin
            .write_all(path.as_bytes())
            .and_then(|()| stdin.write_all(&[0]))
            .and_then(|()| stdin.flush())
            .map_err(|error| RuntimeError::new("git", error.to_string()))?;
        let mut fields = Vec::with_capacity(4);
        for _ in 0..4 {
            let mut field = Vec::new();
            self.stdout
                .read_until(0, &mut field)
                .map_err(|error| RuntimeError::new("git", error.to_string()))?;
            if field.pop() != Some(0) {
                return Err(RuntimeError::new(
                    "git",
                    "git check-ignore returned an incomplete response",
                ));
            }
            fields.push(field);
        }
        Ok(!fields[0].is_empty() && !fields[2].starts_with(b"!"))
    }

    fn finish(mut self) -> Result<(), RuntimeError> {
        self.stdin.take();
        let status = self
            .child
            .wait()
            .map_err(|error| RuntimeError::new("git", error.to_string()))?;
        if !status.success() && status.code() != Some(1) {
            return Err(RuntimeError::new(
                "git",
                "git check-ignore failed while filtering untracked sources",
            ));
        }
        Ok(())
    }
}

pub(super) fn normalize_stored(stored: &mut StoredIndex) {
    normalize_documents(stored);
    if stored.arcs.iter().any(|arc| arc.evidence.is_none()) {
        migrate_arcs(stored);
    }
    super::php_resolution::normalize(stored);
    refresh_proof_gaps(stored);
    // QueryIndex stores positions into normalized documents and arcs.
    rebuild_query_index(stored);
}

pub(super) fn normalize_documents(stored: &mut StoredIndex) {
    for document in &mut stored.documents {
        if document.provenance == "SYNTAX" && document.body_start == 0 && document.body_end == 0 {
            document.body_start = document.span_start;
            document.body_end = usize::MAX;
        }
    }
    stored.documents.sort_by(|left, right| {
        (&left.path, left.span_start, left.node_id).cmp(&(
            &right.path,
            right.span_start,
            right.node_id,
        ))
    });
    stored.documents.dedup_by_key(|document| document.node_id);
    stored.coverage.excluded_paths.sort();
    stored.coverage.excluded_paths.dedup();
    stored.coverage.parser_error_ranges.sort();
    stored.coverage.parser_error_ranges.dedup();
    stored.coverage.dynamic_dispatch.sort();
    stored.coverage.dynamic_dispatch.dedup();
    stored.coverage.stale_paths.sort();
    stored.coverage.stale_paths.dedup();
}

fn migrate_arcs(stored: &mut StoredIndex) {
    let mut migrated = rebuild_arcs_with_cargo(
        &stored.documents,
        &stored.path_hashes,
        &stored.go_modules,
        &stored.cargo_manifests,
        &stored.rust_files,
        &stored.ts_files,
        &stored.ts_resolution_configs,
    );
    migrated.extend(
        stored
            .arcs
            .iter()
            .filter(|arc| arc.evidence.is_some())
            .cloned(),
    );
    migrated.sort_by_key(|arc| (arc.source, arc.target, arc.kind, arc.evidence.clone()));
    migrated.dedup();
    stored.arcs = migrated;
}

// Re-evaluate unresolved bindings, including PHP type references. A site is
// discharged only by the expected relation with a current source hash. The v1
// coverage schema stores these binding gaps in its legacy dynamic_dispatch list.
pub(super) fn refresh_proof_gaps(stored: &mut StoredIndex) {
    refresh_proof_gaps_with_paths(stored, &mut Default::default());
}

pub(super) fn refresh_proof_gaps_with_paths(
    stored: &mut StoredIndex,
    paths: &mut super::ts_helpers::ModulePaths,
) {
    super::ts_dependency_resolution::normalize(stored, paths);
    super::python_import_resolution::normalize(stored);
    if cgrx_languages::EXPERIMENTAL_JAVASCRIPT_ENABLED {
        super::javascript_resolution::normalize(stored);
    }
    // Keep one location string per site. The final coverage list is sorted
    // independently, so the intermediate table needs no ordering.
    struct Site<'a> {
        kind: cgrx_core::RelationKind,
        dynamic: Option<(&'a str, usize, usize)>,
        proven: bool,
    }
    let mut sites = HashMap::new();
    for doc in &stored.documents {
        let dynamic = doc
            .semantic_tags
            .iter()
            .any(|tag| tag == "DYNAMIC_DISPATCH" || tag == "DYNAMIC_PROPERTY");
        if dynamic
            || doc.go_import_path.is_some()
            || (doc.path.ends_with(".py")
                && doc.provenance == "CALLS"
                && doc.semantic_tags.iter().any(|tag| tag == "EXACT_CALL"))
            || (matches!(doc.provenance.as_str(), "CALLS" | "REFERENCES")
                && super::php_resolution::is_php_path(&doc.path))
            || doc
                .semantic_tags
                .iter()
                .any(|tag| tag == "GO_LOCAL_CONSTRUCTOR_CALL")
            || doc
                .semantic_tags
                .iter()
                .any(|tag| tag == "JAVA_CONSTRUCTOR_CALL")
            || doc.semantic_tags.iter().any(|tag| {
                matches!(
                    tag.as_str(),
                    "TS_IMPORT_CALL"
                        | "TS_IMPORT_REJECTED"
                        | "TS_IMPORT_BINDING"
                        | "TS_DECLARATION_REFERENCE"
                )
            })
            || doc.path.ends_with(".rs")
                && doc.provenance == "CALLS"
                && doc.qualified_name.contains("::")
        {
            let kind = match doc.provenance.as_str() {
                "REFERENCES" => cgrx_core::RelationKind::References,
                "IMPORTS" => cgrx_core::RelationKind::Imports,
                _ => cgrx_core::RelationKind::Calls,
            };
            let location = format!("{}:{}-{}", doc.path, doc.span_start, doc.span_end);
            let site = sites.entry(location).or_insert(Site {
                kind,
                dynamic: None,
                proven: false,
            });
            site.kind = kind;
            if dynamic {
                site.dynamic = Some((doc.path.as_str(), doc.span_start, doc.span_end));
            }
        }
    }
    if sites.is_empty() {
        return;
    }
    for arc in &stored.arcs {
        if let Some(evidence) = &arc.evidence
            && evidence.is_definitive()
            && stored.path_hashes.get(&evidence.path) == Some(&evidence.source_hash)
            && let Some(site) = sites.get_mut(&format!(
                "{}:{}-{}",
                evidence.path, evidence.span.start, evidence.span.end
            ))
            && site.kind == arc.kind
        {
            site.proven = true;
        }
    }
    stored
        .coverage
        .dynamic_dispatch
        .retain(|location| !sites.contains_key(location));
    let mut unresolved_dynamic = Vec::new();
    for (location, site) in sites {
        if site.proven {
            continue;
        }
        if let Some((path, start, end)) = site.dynamic {
            unresolved_dynamic.push((path, start, end, location));
        } else {
            stored.coverage.dynamic_dispatch.push(location);
        }
    }
    stored
        .coverage
        .dynamic_dispatch
        .extend(outermost_dynamic_sites(unresolved_dynamic));
    stored.coverage.dynamic_dispatch.sort();
    stored.coverage.dynamic_dispatch.dedup();
}

// Sort by file, then opening position, with enclosing spans first. A running
// maximum end replaces comparing every unresolved site with every other site.
fn outermost_dynamic_sites<T>(mut sites: Vec<(&str, usize, usize, T)>) -> Vec<T> {
    sites.sort_unstable_by_key(|(path, start, end, _)| (*path, *start, std::cmp::Reverse(*end)));
    let mut outer: Option<(&str, usize, usize)> = None;
    let mut result = Vec::new();
    for (path, start, end, location) in sites {
        let contained =
            outer.is_some_and(|(p, s, e)| p == path && end <= e && (start, end) != (s, e));
        if !contained {
            result.push(location);
        }
        if outer.is_none_or(|(p, _, e)| p != path || end > e) {
            outer = Some((path, start, end));
        }
    }
    result
}

// Bounded by distinct consulted document/evidence/coverage paths, and dropped
// at query end. Never attach this cache to Runtime or a persisted generation.
pub(super) struct ScopedQuery<'a, F> {
    scope: &'a Scope,
    paths: BTreeMap<&'a str, bool>,
    // Endpoint eligibility only; document filtering must retain path identity
    // even when distinct records share a node ID.
    live: Option<BTreeSet<u64>>,
    matches_scope: F,
}

impl<'a, F: FnMut(&str, &Scope) -> bool> ScopedQuery<'a, F> {
    pub(super) fn new(stored: &'a StoredIndex, scope: &'a Scope, matches_scope: F) -> Self {
        let mut query = Self {
            scope,
            paths: BTreeMap::new(),
            live: None,
            matches_scope,
        };
        let imports = scope.relation_kinds.is_empty()
            || scope
                .relation_kinds
                .contains(&cgrx_core::RelationKind::Imports);
        let mut live: BTreeSet<_> = if stored.query_index.ready {
            stored
                .query_index
                .syntax_document_indices_by_path
                .iter()
                .filter(|(path, _)| query.contains_path(path))
                .flat_map(|(_, indices)| {
                    indices.iter().filter_map(|index| {
                        stored
                            .documents
                            .get(*index)
                            .map(|document| document.node_id)
                    })
                })
                .collect()
        } else {
            stored
                .documents
                .iter()
                .filter(|document| {
                    document.provenance == "SYNTAX" && query.contains_path(&document.path)
                })
                .map(|document| document.node_id)
                .collect()
        };
        if imports {
            let imports = query.import_documents(stored);
            live.extend(imports.iter().map(|d| d.node_id));
        }
        query.live = Some(live);
        query
    }

    pub(super) fn for_task(stored: &'a StoredIndex, scope: &'a Scope, matches_scope: F) -> Self {
        // Indexed arcs already require both endpoints to be live syntax
        // or named imports. Only narrower scopes need a fresh node set.
        if stored.query_index.ready
            && scope.include.is_empty()
            && scope.exclude.is_empty()
            && scope
                .relation_kinds
                .contains(&cgrx_core::RelationKind::Imports)
        {
            Self {
                scope,
                paths: BTreeMap::new(),
                live: None,
                matches_scope,
            }
        } else {
            Self::new(stored, scope, matches_scope)
        }
    }

    fn allows_endpoints(&self, arc: &StoredArc) -> bool {
        self.live
            .as_ref()
            .is_none_or(|live| live.contains(&arc.source) && live.contains(&arc.target))
    }

    pub(super) fn contains_path(&mut self, path: &'a str) -> bool {
        *self
            .paths
            .entry(path)
            .or_insert_with(|| (self.matches_scope)(path, self.scope))
    }

    pub(super) fn coverage(&mut self, coverage: &'a CoverageMetadata) -> CoverageMetadata {
        coverage_for_scope_with_matcher(coverage, self.scope, &mut |path, _| {
            self.contains_path(path)
        })
    }

    pub(super) fn documents<'s: 'a>(&mut self, stored: &'s StoredIndex) -> Vec<&'s StoredDocument> {
        if stored.query_index.ready {
            let mut documents = Vec::new();
            for (path, indices) in &stored.query_index.document_indices_by_path {
                if !self.contains_path(path) {
                    continue;
                }
                documents.extend(
                    indices
                        .iter()
                        .filter_map(|index| stored.documents.get(*index)),
                );
            }
            return documents;
        }
        stored
            .documents
            .iter()
            .filter(|document| self.contains_path(&document.path))
            .collect()
    }

    pub(super) fn syntax_documents<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
    ) -> Vec<&'s StoredDocument> {
        if stored.query_index.ready {
            let mut documents = Vec::new();
            for (path, indices) in &stored.query_index.syntax_document_indices_by_path {
                if !self.contains_path(path) {
                    continue;
                }
                documents.extend(
                    indices
                        .iter()
                        .filter_map(|index| stored.documents.get(*index)),
                );
            }
            return documents;
        }
        stored
            .documents
            .iter()
            .filter(|document| {
                document.provenance == "SYNTAX" && self.contains_path(&document.path)
            })
            .collect()
    }

    pub(super) fn import_documents<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
    ) -> Vec<&'s StoredDocument> {
        if stored.query_index.ready {
            let mut result = Vec::new();
            for (path, indices) in &stored.query_index.import_document_indices_by_path {
                if self.contains_path(path) {
                    result.extend(indices.iter().filter_map(|i| stored.documents.get(*i)));
                }
            }
            result
        } else {
            stored
                .documents
                .iter()
                .filter(|d| named_import_document(d) && self.contains_path(&d.path))
                .collect()
        }
    }

    pub(super) fn relationship_documents<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
    ) -> Vec<&'s StoredDocument> {
        let mut documents = self.syntax_documents(stored);
        if self.scope.relation_kinds.is_empty()
            || self
                .scope
                .relation_kinds
                .contains(&cgrx_core::RelationKind::Imports)
        {
            documents.extend(self.import_documents(stored));
        }
        documents
    }

    pub(super) fn matching_symbols<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
        symbol: &str,
        path: Option<&str>,
    ) -> Vec<&'s StoredDocument> {
        if !stored.query_index.ready {
            let mut exact = stored
                .documents
                .iter()
                .filter(|document| {
                    document.provenance == "SYNTAX"
                        && self.contains_path(&document.path)
                        && path.is_none_or(|path| document.path == path)
                        && document.qualified_name == symbol
                })
                .collect::<Vec<_>>();
            if exact.is_empty() {
                let folded = symbol.to_lowercase();
                exact = stored
                    .documents
                    .iter()
                    .filter(|document| {
                        document.provenance == "SYNTAX"
                            && self.contains_path(&document.path)
                            && path.is_none_or(|path| document.path == path)
                            && document.qualified_name.to_lowercase() == folded
                    })
                    .collect();
            }
            exact.sort_by_key(|document| {
                (
                    document.path.as_str(),
                    document.span_start,
                    document.node_id,
                )
            });
            return exact;
        }

        let collect = |indices: Option<&Vec<usize>>, this: &mut Self| {
            indices
                .into_iter()
                .flatten()
                .filter_map(|index| stored.documents.get(*index))
                .filter(|document| {
                    this.contains_path(&document.path)
                        && path.is_none_or(|path| document.path == path)
                })
                .collect::<Vec<_>>()
        };
        let mut matches = collect(
            stored.query_index.syntax_documents_by_name.get(symbol),
            self,
        );
        if matches.is_empty() {
            let folded = symbol.to_lowercase();
            matches = collect(
                stored
                    .query_index
                    .syntax_documents_by_folded_name
                    .get(&folded),
                self,
            );
        }
        matches.sort_by_key(|document| {
            (
                document.path.as_str(),
                document.span_start,
                document.node_id,
            )
        });
        matches
    }

    fn indexed_arcs_for<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
        indices: &[usize],
    ) -> Vec<&'s StoredArc> {
        indices
            .iter()
            .filter_map(|index| stored.arcs.get(*index))
            .filter(|arc| {
                self.scope.relation_kinds.contains(&arc.kind)
                    && self.allows_endpoints(arc)
                    && arc
                        .evidence
                        .as_ref()
                        .is_some_and(|evidence| self.contains_path(&evidence.path))
            })
            .collect()
    }

    pub(super) fn incoming_arcs<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
        node_id: u64,
    ) -> Vec<&'s StoredArc> {
        if stored.query_index.ready {
            let indices = stored
                .query_index
                .incoming_definitive_arcs
                .get(&node_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            return self.indexed_arcs_for(stored, indices);
        }
        self.definitive_arcs(stored)
            .into_iter()
            .filter(|arc| arc.target == node_id)
            .collect()
    }

    pub(super) fn outgoing_arcs<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
        node_id: u64,
    ) -> Vec<&'s StoredArc> {
        if stored.query_index.ready {
            let indices = stored
                .query_index
                .outgoing_definitive_arcs
                .get(&node_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            return self.indexed_arcs_for(stored, indices);
        }
        self.definitive_arcs(stored)
            .into_iter()
            .filter(|arc| arc.source == node_id)
            .collect()
    }

    /// Count distinct scoped relationships only for the requested page nodes.
    ///
    /// Indexed snapshots consult adjacent arcs. The legacy fallback scans the
    /// graph once for the whole page, rather than once per returned definition.
    pub(super) fn relationship_degrees(
        &mut self,
        stored: &'a StoredIndex,
        node_ids: &BTreeSet<u64>,
    ) -> BTreeMap<u64, (usize, usize)> {
        if node_ids.is_empty() {
            return BTreeMap::new();
        }
        if stored.query_index.ready {
            return node_ids
                .iter()
                .map(|node_id| {
                    let incoming: BTreeSet<_> = self
                        .incoming_arcs(stored, *node_id)
                        .into_iter()
                        .map(|arc| (arc.source, arc.target, arc.kind))
                        .collect();
                    let outgoing: BTreeSet<_> = self
                        .outgoing_arcs(stored, *node_id)
                        .into_iter()
                        .map(|arc| (arc.source, arc.target, arc.kind))
                        .collect();
                    (*node_id, (incoming.len(), outgoing.len()))
                })
                .collect();
        }
        let distinct: BTreeSet<_> = self
            .definitive_arcs(stored)
            .into_iter()
            .filter(|arc| node_ids.contains(&arc.source) || node_ids.contains(&arc.target))
            .map(|arc| (arc.source, arc.target, arc.kind))
            .collect();
        let mut degrees = BTreeMap::<u64, (usize, usize)>::new();
        for (source, target, _) in distinct {
            if node_ids.contains(&source) {
                degrees.entry(source).or_default().1 += 1;
            }
            if node_ids.contains(&target) {
                degrees.entry(target).or_default().0 += 1;
            }
        }
        degrees
    }

    pub(super) fn definitive_arcs<'s: 'a>(
        &mut self,
        stored: &'s StoredIndex,
    ) -> Vec<&'s StoredArc> {
        if stored.query_index.ready {
            return stored
                .query_index
                .definitive_arc_indices
                .iter()
                .filter_map(|index| stored.arcs.get(*index))
                .filter(|arc| {
                    self.scope.relation_kinds.contains(&arc.kind)
                        && self.allows_endpoints(arc)
                        && arc
                            .evidence
                            .as_ref()
                            .is_some_and(|evidence| self.contains_path(&evidence.path))
                })
                .collect();
        }
        stored
            .arcs
            .iter()
            .filter(|arc| {
                self.scope.relation_kinds.contains(&arc.kind)
                    && self.allows_endpoints(arc)
                    && arc.evidence.as_ref().is_some_and(|evidence| {
                        evidence.is_definitive()
                            && self.contains_path(&evidence.path)
                            && stored.path_hashes.get(&evidence.path) == Some(&evidence.source_hash)
                    })
            })
            .collect()
    }
}

pub(super) fn definitive_stored_arcs<'a>(
    stored: &'a StoredIndex,
    scope: &Scope,
) -> Vec<&'a StoredArc> {
    ScopedQuery::new(stored, scope, path_in_scope).definitive_arcs(stored)
}

pub(super) fn matching_symbols<'a>(
    stored: &'a StoredIndex,
    symbol: &str,
    path: Option<&str>,
) -> Vec<&'a StoredDocument> {
    if !stored.query_index.ready {
        let mut exact = stored
            .documents
            .iter()
            .filter(|document| {
                document.provenance == "SYNTAX"
                    && path.is_none_or(|path| document.path == path)
                    && document.qualified_name == symbol
            })
            .collect::<Vec<_>>();
        if exact.is_empty() {
            let folded = symbol.to_lowercase();
            exact = stored
                .documents
                .iter()
                .filter(|document| {
                    document.provenance == "SYNTAX"
                        && path.is_none_or(|path| document.path == path)
                        && document.qualified_name.to_lowercase() == folded
                })
                .collect();
        }
        exact.sort_by_key(|document| {
            (
                document.path.as_str(),
                document.span_start,
                document.node_id,
            )
        });
        return exact;
    }

    let collect = |indices: Option<&Vec<usize>>| {
        indices
            .into_iter()
            .flatten()
            .filter_map(|index| stored.documents.get(*index))
            .filter(|document| path.is_none_or(|path| document.path == path))
            .collect::<Vec<_>>()
    };
    let mut matches = collect(stored.query_index.syntax_documents_by_name.get(symbol));
    if matches.is_empty() {
        let folded = symbol.to_lowercase();
        matches = collect(
            stored
                .query_index
                .syntax_documents_by_folded_name
                .get(&folded),
        );
    }
    matches.sort_by_key(|document| {
        (
            document.path.as_str(),
            document.span_start,
            document.node_id,
        )
    });
    matches
}

pub(super) fn path_documents<'a>(stored: &'a StoredIndex, path: &str) -> Vec<&'a StoredDocument> {
    if stored.query_index.ready {
        return stored
            .query_index
            .document_indices_by_path
            .get(path)
            .into_iter()
            .flatten()
            .map(|&i| &stored.documents[i])
            .collect();
    }
    stored.documents.iter().filter(|d| d.path == path).collect()
}

pub(super) fn syntax_document(stored: &StoredIndex, node_id: u64) -> Option<&StoredDocument> {
    if stored.query_index.ready {
        let indices = stored.query_index.syntax_documents_by_node.get(&node_id)?;
        let [index] = indices.as_slice() else {
            return None;
        };
        return stored.documents.get(*index);
    }
    let mut matches = stored
        .documents
        .iter()
        .filter(|document| document.provenance == "SYNTAX" && document.node_id == node_id);
    let document = matches.next()?;
    matches.next().is_none().then_some(document)
}

#[cfg(test)]
thread_local! { pub(super) static FULL_REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) fn rebuild_refreshed_arcs(stored: &StoredIndex) -> Vec<StoredArc> {
    #[cfg(test)]
    FULL_REBUILDS.set(FULL_REBUILDS.get() + 1);
    rebuild_document_arcs(stored, |_| true, &mut Default::default())
}

pub(super) fn rebuild_document_arcs(
    stored: &StoredIndex,
    include: impl Fn(&str) -> bool,
    paths: &mut super::ts_helpers::ModulePaths,
) -> Vec<StoredArc> {
    // Rebuild CALLS and syntax containment from the effective documents and
    // hashes. Other relation proofs lack a refresh rebuilder and are invalidated.
    let mut arcs = super::arc_resolution::rebuild_with_paths(
        &stored.documents,
        &stored.path_hashes,
        &stored.go_modules,
        &stored.cargo_manifests,
        &stored.rust_files,
        &stored.ts_files,
        &stored.ts_resolution_configs,
        paths,
        false,
    );

    arcs.extend(super::containment::syntax_containment_arcs_for(
        &stored.documents,
        &stored.path_hashes,
        include,
    ));
    arcs.sort_by(|a, b| {
        (a.source, a.target, a.kind, &a.evidence).cmp(&(b.source, b.target, b.kind, &b.evidence))
    });
    arcs.dedup();
    arcs
}

pub(super) fn changed_paths(
    base: &BTreeMap<String, Hash32>,
    current: &BTreeMap<String, Hash32>,
) -> BTreeSet<String> {
    base.keys()
        .chain(current.keys())
        .filter(|path| base.get(*path) != current.get(*path))
        .cloned()
        .collect()
}

pub(super) fn working_tree_digest(
    changed: &BTreeSet<String>,
    current: &BTreeMap<String, Hash32>,
) -> Hash32 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"cgrx-working-tree-v1\0");
    for path in changed {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        if let Some(hash) = current.get(path) {
            hasher.update(&hash.0);
        } else {
            hasher.update(b"deleted");
        }
        hasher.update(b"\0");
    }
    Hash32(*hasher.finalize().as_bytes())
}

#[cfg(test)]
mod proof_gap_tests {
    use super::outermost_dynamic_sites;

    #[test]
    fn sweep_matches_pairwise_containment_for_overlapping_and_nested_sites() {
        // Include equal starts/ends, empty spans, duplicates and separate files.
        let sites: Vec<_> = ["a.rs", "b.rs"]
            .into_iter()
            .flat_map(|path| {
                (0..24).flat_map(move |start| {
                    (start..24).map(move |end| (path, start, end, format!("{path}:{start}-{end}")))
                })
            })
            .collect();
        for stride in [1, 2, 5, 7, 11, 19] {
            let selected: Vec<_> = sites
                .iter()
                .step_by(stride)
                .map(|(p, s, e, l)| (*p, *s, *e, l.as_str()))
                .rev()
                .collect();
            let mut expected: Vec<_> = selected
                .iter()
                .filter(|(p, s, e, _)| {
                    !selected
                        .iter()
                        .any(|(op, os, oe, _)| op == p && (os, oe) != (s, e) && os <= s && oe >= e)
                })
                .map(|(_, _, _, l)| *l)
                .collect();
            let mut actual = outermost_dynamic_sites(selected);
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected);
        }
        assert_eq!(
            outermost_dynamic_sites(vec![("a", 1, 3, "x"), ("a", 1, 3, "y")]).len(),
            2
        );
    }
}
