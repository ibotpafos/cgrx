//! TypeScript resolution and inventory helper functions.
//!
//! These functions handle TS config parsing, module resolution,
//! inventory scanning, path validation, and source fingerprinting.

use std::borrow::{Borrow, Cow};
#[cfg(test)]
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use cgrx_core::Hash32;
use cgrx_languages::ts_imports::TsFileFacts;
use rayon::prelude::*;
use serde_json::Value;

use super::crosses_nested_git_boundary;
use super::ts_config::{self, TsResolutionConfig};
use super::{RuntimeError, SourceFingerprint, StoredIndex, StoredTsFileFacts};

// Count actual operations, not their callers. These thread-local counters exist
// only in test builds, so parallel tests cannot alter each other's measurements.
#[cfg(test)]
thread_local! {
    pub(super) static DIRECTORY_READS: Cell<usize> = const { Cell::new(0) };
    pub(super) static SOURCE_READS: Cell<usize> = const { Cell::new(0) };
    static BLOCKER_READS: Cell<usize> = const { Cell::new(0) };
    pub(super) static INVENTORY_BUILDS: Cell<usize> = const { Cell::new(0) };
    pub(super) static MODULE_EXPANSIONS: Cell<usize> = const { Cell::new(0) };
}

// ExtractedPath and ExtractedSource are defined in extraction.rs

// Retain every candidate path, including stale/invalid competitors. Only a
// current valid file can support a proof. Borrow its immutable facts instead of
// cloning the whole declaration ledger on every graph reconstruction.
pub(super) fn ts_current_inventory<'a>(
    files: &'a BTreeMap<String, StoredTsFileFacts>,
    hashes: &BTreeMap<String, Hash32>,
) -> BTreeMap<String, Cow<'a, TsFileFacts>> {
    files
        .iter()
        .map(|(path, stored)| {
            let mut facts = Cow::Borrowed(&stored.facts);
            if stored.facts.valid && hashes.get(path) != Some(&stored.source_hash) {
                facts.to_mut().valid = false;
            }
            (path.clone(), facts)
        })
        .collect()
}

pub(super) fn is_ts_resolution_config(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "tsconfig.json" | "jsconfig.json"))
}

pub(super) fn is_ts_inventory_path(path: &Path) -> bool {
    is_ts_resolution_config(path)
        || path.file_name().and_then(|name| name.to_str()) == Some("package.json")
        || matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("js" | "jsx" | "json" | "mjs" | "cjs")
        )
}

pub(super) fn inventory_facts(relative: &str, source: &[u8]) -> TsFileFacts {
    let mut facts = TsFileFacts::default();
    if cgrx_languages::EXPERIMENTAL_JAVASCRIPT_ENABLED
        && Path::new(relative)
            .file_name()
            .and_then(|name| name.to_str())
            == Some("package.json")
    {
        use cgrx_languages::javascript::PackageKind;
        facts.javascript_package = Some(match serde_json::from_slice::<Value>(source) {
            Ok(Value::Object(package)) => match package.get("type") {
                None => PackageKind::Automatic,
                Some(Value::String(kind)) if kind == "module" => PackageKind::Esm,
                Some(Value::String(kind)) if kind == "commonjs" => PackageKind::CommonJs,
                _ => PackageKind::Unsupported,
            },
            _ => PackageKind::Unsupported,
        });
    }
    facts
}

pub(super) fn ts_resolution_config_supported(source: &[u8]) -> bool {
    let Ok(Value::Object(root)) = serde_json::from_slice(source) else {
        return false;
    };
    if root.contains_key("extends") || root.contains_key("references") {
        return false;
    }
    let Some(options) = root.get("compilerOptions") else {
        return true;
    };
    let Value::Object(options) = options else {
        return false;
    };
    const RESOLUTION_KEYS: &[&str] = &[
        "allowJs",
        "baseUrl",
        "customConditions",
        "moduleResolution",
        "moduleSuffixes",
        "paths",
        "resolveJsonModule",
        "rootDirs",
    ];
    !RESOLUTION_KEYS.iter().any(|key| options.contains_key(*key))
}

pub(super) fn ts_config_supported_for(
    path: &str,
    configs: &BTreeMap<String, TsResolutionConfig>,
) -> bool {
    ts_config::nearest(path, configs).is_none_or(|config| config.supported)
}

impl super::Runtime {
    /// Traverse the current TS graph from all selected tests. Recheck source
    /// hashes because an omitted edge would incorrectly permit a cache hit.
    pub fn test_dependency_hash(&self, root: &Path, tests: Vec<String>) -> Option<blake3::Hash> {
        let mut pending = tests;
        let mut seen = BTreeSet::new();
        let mut digest = blake3::Hasher::new();
        let mut budget = 4 * 1024 * 1024u64;
        while let Some(path) = pending.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            let file = self.stored.ts_files.get(&path)?;
            if seen.len() > 256
                || file.inventory_only
                || !file.facts.valid
                || !path.ends_with(".ts")
                || path.ends_with(".d.ts")
            {
                return None;
            }
            let full = root.join(&path);
            if full.canonicalize().ok()? != full {
                return None;
            }
            budget = budget.checked_sub(std::fs::metadata(&full).ok()?.len())?;
            let source = std::fs::read(full).ok()?;
            if Hash32(*blake3::hash(&source).as_bytes()) != file.source_hash {
                return None;
            }
            digest
                .update(path.as_bytes())
                .update(&[0])
                .update(&file.source_hash.0);
            for module in cgrx_languages::ts_imports::static_modules(&path, &source)? {
                if matches!(
                    module.as_str(),
                    "node:test" | "node:assert/strict" | "node:assert" | "vitest"
                ) {
                    continue;
                }
                let relative = if module.starts_with('.') {
                    module
                } else {
                    ts_config::mapped(&path, &module, &self.stored.ts_resolution_configs)?
                };
                let mut candidates =
                    cgrx_languages::ts_imports::module_candidates(&path, &relative)
                        .into_iter()
                        .filter(|p| root.join(p).try_exists().unwrap_or(true));
                let target = candidates.next()?;
                if candidates.next().is_some() {
                    return None;
                }
                pending.push(target);
            }
        }
        (!seen.is_empty()).then(|| digest.finalize())
    }
}

// Only immutable specifiers are deduplicated, within one source/pass. File,
// config and directory witnesses are still re-observed on every refresh.
pub(super) fn ts_module_specifiers(facts: &TsFileFacts) -> BTreeSet<&str> {
    facts
        .imports
        .iter()
        .map(|import| import.module.as_str())
        .chain(facts.exports.values().flatten().filter_map(|export| {
            if let cgrx_languages::ts_imports::Export::From { module, .. } = export {
                Some(module.as_str())
            } else {
                None
            }
        }))
        .chain(
            facts
                .declaration_facts
                .iter()
                .flat_map(|facts| facts.imports.iter().map(|i| i.module.as_str())),
        )
        .chain(facts.declaration_facts.iter().flat_map(|facts| {
            facts.exports.values().flatten().filter_map(|export| {
                if let cgrx_languages::ts_declarations::Export::From { module, .. } = export {
                    Some(module.as_str())
                } else {
                    None
                }
            })
        }))
        .chain(facts.declaration_facts.iter().flat_map(|facts| {
            facts
                .augmentations
                .iter()
                .filter_map(|a| a.module.as_deref())
        }))
        .collect()
}

pub(super) fn ts_config_modules<F: Borrow<StoredTsFileFacts>>(
    files: &BTreeMap<String, F>,
    configs: &BTreeMap<String, TsResolutionConfig>,
) -> BTreeMap<(String, String), String> {
    let mut modules = BTreeMap::new();
    for (path, stored) in files {
        let stored = stored.borrow();
        for module in ts_module_specifiers(&stored.facts) {
            if let Some(mapped) = ts_config::mapped(path, module, configs) {
                modules.insert((path.clone(), module.to_owned()), mapped);
            }
        }
    }
    modules
}

pub(super) fn ts_inventory_candidates<F: Borrow<StoredTsFileFacts>>(
    ts_files: &BTreeMap<String, F>,
) -> BTreeSet<String> {
    #[cfg(test)]
    INVENTORY_BUILDS.with(|count| count.set(count.get() + 1));
    let mut paths = BTreeSet::new();
    for (caller, stored) in ts_files.iter().filter(|(path, _)| {
        path.ends_with(".ts") && !path.ends_with(".d.ts")
            || path.ends_with(".tsx")
            || (cgrx_languages::EXPERIMENTAL_JAVASCRIPT_ENABLED
                && matches!(
                    Path::new(path).extension().and_then(|s| s.to_str()),
                    Some("js" | "mjs" | "cjs")
                ))
    }) {
        let stored = stored.borrow();
        paths.insert(caller.clone());
        // A failed probe such as icon.svg/index.ts is not a caller. Keep
        // checking the path without discovering configs below a regular file.
        if stored.inventory_only
            && stored.source_hash == Hash32(*blake3::hash(b"CGRX_TS_UNREADABLE_SOURCE").as_bytes())
        {
            continue;
        }
        let mut directory: Vec<_> = caller.split('/').collect();
        directory.pop();
        let mut ancestor = directory.clone();
        loop {
            let prefix = ancestor.join("/");
            for name in ["tsconfig.json", "jsconfig.json"]
                .into_iter()
                .chain(stored.facts.javascript.is_some().then_some("package.json"))
            {
                paths.insert(if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix}/{name}")
                });
            }
            if ancestor.pop().is_none() {
                break;
            }
        }
        for module in ts_module_specifiers(&stored.facts) {
            #[cfg(test)]
            MODULE_EXPANSIONS.with(|count| count.set(count.get() + 1));
            paths.extend(cgrx_languages::ts_imports::module_candidates(
                caller, module,
            ));
        }
        if let Some(facts) = &stored.facts.javascript {
            for import in &facts.imports {
                paths.extend(cgrx_languages::javascript::module_candidates(
                    caller,
                    &import.module,
                    import.kind,
                ));
            }
        }
    }
    paths
}

#[cfg(test)]
fn ts_paths_portable_for(
    dependencies: &[String],
    ts_files: &BTreeMap<String, StoredTsFileFacts>,
    configs: &BTreeMap<String, TsResolutionConfig>,
) -> bool {
    let Some(expected) = ts_portability_candidates(dependencies, ts_files, configs) else {
        return false;
    };
    ts_files.keys().all(|actual| {
        expected
            .get(&actual.to_ascii_lowercase())
            .is_none_or(|path| path == actual)
    })
}

fn ts_portability_candidates(
    dependencies: &[String],
    ts_files: &BTreeMap<String, StoredTsFileFacts>,
    configs: &BTreeMap<String, TsResolutionConfig>,
) -> Option<BTreeMap<String, String>> {
    let dependency_files: BTreeMap<_, _> = dependencies
        .iter()
        .filter_map(|path| ts_files.get(path).map(|facts| (path.clone(), facts)))
        .collect();
    let mut expected = ts_inventory_candidates(&dependency_files);
    for ((from, _), mapped) in ts_config_modules(&dependency_files, configs) {
        expected.extend(cgrx_languages::ts_imports::module_candidates(
            &from, &mapped,
        ));
    }
    let mut folded = BTreeMap::new();
    for path in expected {
        if folded.insert(path.to_ascii_lowercase(), path).is_some() {
            return None;
        }
    }
    Some(folded)
}

const MAX_PROBE_TEXT: usize = 16 * 1024 * 1024;

// Only path-derived data may outlive one reconstruction. TsProbes is
// discarded on inventory, config, or module specifier changes.
#[derive(Default)]
pub(super) struct ModulePaths {
    pub reverse: Option<BTreeMap<String, Vec<String>>>,
    pub aliases: std::sync::OnceLock<BTreeMap<(String, String), String>>,
    pub cases: CaseCache,
}

#[derive(Default)]
pub(super) struct CaseCache {
    candidates: BTreeMap<String, Option<BTreeMap<String, String>>>,
    cached_bytes: usize,
}

// All inventory entries count, even presence-only or invalid facts.
pub(super) struct TsCaseInventory<'a> {
    files: &'a BTreeMap<String, StoredTsFileFacts>,
    configs: &'a BTreeMap<String, TsResolutionConfig>,
    folded: BTreeMap<String, Option<&'a str>>,
    pub cache: CaseCache,
}

impl<'a> TsCaseInventory<'a> {
    pub(super) fn new(
        files: &'a BTreeMap<String, StoredTsFileFacts>,
        configs: &'a BTreeMap<String, TsResolutionConfig>,
    ) -> Self {
        let mut actual = BTreeMap::new();
        for path in files.keys() {
            actual
                .entry(path.to_ascii_lowercase())
                .and_modify(|entry| *entry = None)
                .or_insert(Some(path.as_str()));
        }
        Self {
            files,
            configs,
            folded: actual,
            cache: Default::default(),
        }
    }

    pub(super) fn portable_for(&mut self, dependencies: &[String]) -> bool {
        // Evict only between proofs, never halfway through a conflict check.
        if self.cache.cached_bytes >= MAX_PROBE_TEXT {
            self.cache.candidates.clear();
            self.cache.cached_bytes = 0;
        }
        for path in dependencies {
            let candidates = self
                .cache
                .candidates
                .entry(path.clone())
                .or_insert_with(|| {
                    let mut expected = ts_portability_candidates(
                        std::slice::from_ref(path),
                        self.files,
                        self.configs,
                    )?;
                    // Every file has to agree with known spellings. Only absent
                    // probes can still disagree across two otherwise valid files.
                    let mut valid = true;
                    expected.retain(|key, spelling| {
                        if let Some(actual) = self.folded.get(key) {
                            valid &= *actual == Some(spelling.as_str());
                            return false;
                        }
                        self.cache.cached_bytes += key.len() + spelling.len();
                        true
                    });
                    valid.then_some(expected)
                });
            if candidates.is_none() {
                return false;
            }
        }
        if dependencies.len() < 2 {
            return true;
        }
        let mut seen = std::collections::HashMap::new();
        for path in dependencies {
            for (key, spelling) in self.cache.candidates[path].as_ref().expect("checked above") {
                if seen
                    .insert(key, spelling)
                    .is_some_and(|old| old != spelling)
                {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
#[test]
fn overlapping_ts_proofs_expand_each_source_once_and_detect_cross_file_conflicts() {
    let files = [
        ("one.ts", "./Worker"),
        ("two.ts", "./worker"),
        ("three.ts", "./other"),
    ]
    .into_iter()
    .map(|(path, module)| {
        let source = format!("import {{ f }} from '{module}'; export function call() {{ f(); }}");
        (
            path.to_owned(),
            StoredTsFileFacts {
                source_hash: Hash32(*blake3::hash(source.as_bytes()).as_bytes()),
                facts: TsFileFacts::parse(path, source.as_bytes()),
                inventory_only: false,
            },
        )
    })
    .collect();
    let configs = BTreeMap::new();
    let mut cases = TsCaseInventory::new(&files, &configs);
    MODULE_EXPANSIONS.set(0);
    for (a, b, expected) in [
        ("one.ts", "three.ts", true),
        ("two.ts", "three.ts", true),
        ("one.ts", "two.ts", false),
        ("one.ts", "one.ts", true),
    ] {
        assert_eq!(cases.portable_for(&[a.to_owned(), b.to_owned()]), expected);
    }
    assert_eq!(MODULE_EXPANSIONS.get(), 3);
    cases.cache.cached_bytes = MAX_PROBE_TEXT;
    assert!(!cases.portable_for(&["one.ts".into(), "two.ts".into()]));
    assert_eq!(MODULE_EXPANSIONS.get(), 5);
}

#[cfg(test)]
#[test]
fn indexed_ts_case_inventory_matches_full_scan_for_presence_blockers() {
    let mut files = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    let mut configs = BTreeMap::new();
    let dependencies = ["src/worker.ts".to_owned()];
    let path = &dependencies[0];
    let paths = [
        ("src/worker.ts", true),
        ("unrelated.ts", true),
        ("src/Worker.ts", false),
        ("src/Worker.TS", false),
    ];
    for (added, expected) in paths {
        store_ts_presence_blocker(
            added,
            Hash32([0; 32]),
            &mut hashes,
            &mut files,
            &mut configs,
        );
        assert_eq!(
            ts_paths_portable_for(&dependencies, &files, &configs),
            expected
        );
        assert_eq!(
            TsCaseInventory::new(&files, &configs).portable_for(&dependencies),
            expected
        );
    }
    files.retain(|key, _| key == path);
    assert!(TsCaseInventory::new(&files, &configs).portable_for(&dependencies));
}

#[cfg(test)]
pub(super) fn store_ts_presence_blocker(
    relative: &str,
    marker: Hash32,
    path_hashes: &mut BTreeMap<String, Hash32>,
    ts_files: &mut BTreeMap<String, StoredTsFileFacts>,
    configs: &mut BTreeMap<String, TsResolutionConfig>,
) {
    if is_ts_resolution_config(Path::new(relative)) {
        configs.insert(relative.to_owned(), TsResolutionConfig::default());
    }
    ts_files.insert(
        relative.to_owned(),
        StoredTsFileFacts {
            source_hash: marker,
            facts: TsFileFacts::default(),
            inventory_only: true,
        },
    );
    path_hashes.insert(relative.to_owned(), marker);
}

pub(super) fn scan_ts_inventory(
    root: &Path,
    path_hashes: &mut BTreeMap<String, Hash32>,
    ts_files: &mut BTreeMap<String, StoredTsFileFacts>,
    configs: &mut BTreeMap<String, TsResolutionConfig>,
) -> Result<(bool, Vec<(String, Hash32)>), RuntimeError> {
    scan_ts_inventory_cached(root, path_hashes, ts_files, configs, &mut BTreeMap::new())
}

pub(super) struct TsInventoryPlan {
    pub(super) changed: bool,
    pub(super) invalid_sources: Vec<(String, Hash32)>,
    path_hashes: BTreeMap<String, Option<Hash32>>,
    ts_files: BTreeMap<String, Option<StoredTsFileFacts>>,
    configs: Option<BTreeMap<String, TsResolutionConfig>>,
}

impl TsInventoryPlan {
    pub(super) fn apply(
        self,
        path_hashes: &mut BTreeMap<String, Hash32>,
        ts_files: &mut BTreeMap<String, StoredTsFileFacts>,
        configs: &mut BTreeMap<String, TsResolutionConfig>,
    ) -> (bool, Vec<(String, Hash32)>) {
        apply_delta(path_hashes, self.path_hashes);
        apply_delta(ts_files, self.ts_files);
        if let Some(updated) = self.configs {
            *configs = updated;
        }
        (self.changed, self.invalid_sources)
    }
}

fn apply_delta<T>(target: &mut BTreeMap<String, T>, delta: BTreeMap<String, Option<T>>) {
    for (path, value) in delta {
        if let Some(value) = value {
            target.insert(path, value);
        } else {
            target.remove(&path);
        }
    }
}

pub(super) fn scan_ts_inventory_cached(
    root: &Path,
    path_hashes: &mut BTreeMap<String, Hash32>,
    ts_files: &mut BTreeMap<String, StoredTsFileFacts>,
    configs: &mut BTreeMap<String, TsResolutionConfig>,
    verified_fingerprints: &mut BTreeMap<String, SourceFingerprint>,
) -> Result<(bool, Vec<(String, Hash32)>), RuntimeError> {
    let plan =
        plan_ts_inventory_cached(root, path_hashes, ts_files, configs, verified_fingerprints);
    Ok(plan.apply(path_hashes, ts_files, configs))
}

// Observe each candidate once. Keep only per-path changes, so neither a
// pinned reader nor a change to one file forces a whole-map copy.
pub(super) fn plan_ts_inventory_cached(
    root: &Path,
    path_hashes: &BTreeMap<String, Hash32>,
    ts_files: &BTreeMap<String, StoredTsFileFacts>,
    configs: &BTreeMap<String, TsResolutionConfig>,
    verified_fingerprints: &mut BTreeMap<String, SourceFingerprint>,
) -> TsInventoryPlan {
    plan_with_probes(
        root,
        path_hashes,
        ts_files,
        configs,
        verified_fingerprints,
        &mut None,
    )
}

// Validate an expansion against the live filesystem, including ignored files.
// Configs and errors still go through discovery on every pass.
#[derive(Default)]
pub(super) struct TsProbes {
    pub paths: ModulePaths,
    root: PathBuf,
    config_candidates: BTreeSet<String>,
    config_paths: BTreeSet<String>,
    missing: Vec<String>,
    sources: Vec<(String, SourceFingerprint)>,
    directories: Vec<(PathBuf, SourceFingerprint)>,
    remaining: BTreeSet<String>,
    blockers: BTreeMap<String, (SourceFingerprint, Hash32)>,
}

impl TsProbes {
    // Only rebase files just read and hashed by the overlay. valid() still
    // checks live stamps, directories, missing candidates and file kinds.
    pub(super) fn rebase_sources(&mut self, proofs: &[(String, SourceFingerprint)]) {
        let updates: BTreeMap<_, _> = proofs.iter().map(|(p, s)| (p.as_str(), *s)).collect();
        for (path, stamp) in &mut self.sources {
            if let Some(new) = updates.get(path.as_str()) {
                *stamp = *new;
            }
        }
    }

    fn still_missing(&self, root: &Path) -> bool {
        let absent = |p: &String| {
            fs::symlink_metadata(root.join(p))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        const CHUNK: usize = 4096;
        if self.missing.len() >= 2 * CHUNK
            && let Ok(pool) = super::extraction::worker_pool()
        {
            return pool.install(|| self.missing.par_iter().with_min_len(CHUNK).all(absent));
        }
        self.missing.iter().all(absent)
    }

    fn valid(&self, root: &Path) -> bool {
        self.root == root
            && self.still_missing(root)
            && self.sources.iter().all(|(p, stamp)| {
                fs::symlink_metadata(root.join(p))
                    .is_ok_and(|m| m.is_file() && source_fingerprint(&m) == *stamp)
            })
            && self.directories.iter().all(|(p, stamp)| {
                fs::symlink_metadata(p)
                    .is_ok_and(|m| m.is_dir() && source_fingerprint(&m) == *stamp)
            })
    }
}

pub(super) fn plan_with_probes(
    root: &Path,
    path_hashes: &BTreeMap<String, Hash32>,
    ts_files: &BTreeMap<String, StoredTsFileFacts>,
    configs: &BTreeMap<String, TsResolutionConfig>,
    verified_fingerprints: &mut BTreeMap<String, SourceFingerprint>,
    probes: &mut Option<TsProbes>,
) -> TsInventoryPlan {
    let mut directory_cache = TsDirectoryCache::default();
    let mut candidates = probes.as_ref().map_or_else(
        || ts_inventory_candidates(ts_files),
        |cached| cached.config_candidates.clone(),
    );
    let original_configs = configs;
    let mut hash_delta = BTreeMap::new();
    let mut files_delta = BTreeMap::new();
    let (collected_configs, config_paths, config_witness) =
        ts_config::collect(root, &candidates, &mut directory_cache);
    #[cfg(test)]
    ts_config::tests::after_collect(root);
    let mut configs = collected_configs;
    let reuse = probes.is_some();
    if let Some(cached) = probes {
        if configs != *original_configs
            || config_paths != cached.config_paths
            || !cached.valid(root)
        {
            *probes = None;
            return plan_with_probes(
                root,
                path_hashes,
                ts_files,
                original_configs,
                verified_fingerprints,
                probes,
            );
        }
        candidates = cached.remaining.clone();
    } else {
        let config_candidates = candidates
            .iter()
            .filter(|p| is_ts_resolution_config(Path::new(p)))
            .cloned()
            .collect();
        candidates.extend(config_paths.iter().cloned());
        for ((from, _), mapped) in ts_config_modules(ts_files, &configs) {
            candidates.extend(cgrx_languages::ts_imports::module_candidates(
                &from, &mapped,
            ));
        }
        // Recheck existing blockers even when their last importer was just removed.
        candidates.extend(
            ts_files
                .iter()
                .filter(|(_, file)| file.inventory_only)
                .map(|(path, _)| path.clone()),
        );
        if !candidates.is_empty()
            && candidates.len() <= 131_072
            && candidates.iter().map(String::len).sum::<usize>() <= MAX_PROBE_TEXT
        {
            *probes = Some(TsProbes {
                root: root.to_owned(),
                config_candidates,
                config_paths,
                ..Default::default()
            });
        }
    }
    let mut cache = probes.as_mut();
    let mut invalid_sources = Vec::new();
    let mut nested_boundary_cache = BTreeMap::new();
    for relative in candidates {
        let absolute = root.join(&relative);
        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A plain parent already witnessed before this failed lookup
                // is checked by valid() on every refresh. Its entry cannot be
                // replaced during this pass without discarding the probes.
                // Never use a stamp first observed *after* a missing lookup.
                if !reuse
                    && let Some(cache) = &mut cache
                    && !absolute
                        .parent()
                        .is_some_and(|p| directory_cache.entries.contains_key(p))
                {
                    cache.missing.push(relative.clone());
                }
                verified_fingerprints.remove(&relative);
                if ts_files
                    .get(&relative)
                    .is_some_and(|stored| !stored.inventory_only)
                {
                    invalid_sources.push((
                        relative,
                        Hash32(*blake3::hash(b"CGRX_TS_MISSING_SOURCE").as_bytes()),
                    ));
                    continue;
                }
                if ts_files
                    .get(&relative)
                    .is_some_and(|stored| stored.inventory_only)
                {
                    files_delta.insert(relative.clone(), None);
                    hash_delta.insert(relative.clone(), None);
                    configs.remove(&relative);
                }
                continue;
            }
            Err(_) => {
                if !reuse && let Some(cache) = &mut cache {
                    cache.remaining.insert(relative.clone());
                }
                verified_fingerprints.remove(&relative);
                let marker = Hash32(*blake3::hash(b"CGRX_TS_UNREADABLE_SOURCE").as_bytes());
                if ts_files
                    .get(&relative)
                    .is_some_and(|stored| !stored.inventory_only)
                {
                    invalid_sources.push((relative, marker));
                } else {
                    let blocker = StoredTsFileFacts {
                        source_hash: marker,
                        facts: TsFileFacts::default(),
                        inventory_only: true,
                    };
                    if ts_files.get(&relative) != Some(&blocker) {
                        files_delta.insert(relative.clone(), Some(blocker));
                    }
                    if path_hashes.get(&relative) != Some(&marker) {
                        hash_delta.insert(relative.clone(), Some(marker));
                    }
                    if is_ts_resolution_config(Path::new(&relative)) {
                        configs.insert(relative.clone(), TsResolutionConfig::default());
                    }
                }
                continue;
            }
        };
        let plain = ts_path_is_plain(root, Path::new(&relative), &mut directory_cache);
        if ts_files
            .get(&relative)
            .is_some_and(|stored| !stored.inventory_only)
        {
            if !plain || !metadata.is_file() {
                verified_fingerprints.remove(&relative);
                invalid_sources.push((
                    relative,
                    Hash32(*blake3::hash(b"CGRX_TS_UNSUPPORTED_PATH_KIND").as_bytes()),
                ));
                continue;
            }
            let fingerprint = source_fingerprint(&metadata);
            if !reuse && let Some(cache) = &mut cache {
                cache.sources.push((relative.clone(), fingerprint));
            }
            // Reuse a content proof only after path-kind validation and only while
            // the device, inode, size, mtime and ctime identity is unchanged.
            if verified_fingerprints.get(&relative) == Some(&fingerprint) {
                continue;
            }
            // Source verification reads only; config discovery has its own witnesses.
            #[cfg(test)]
            SOURCE_READS.with(|count| count.set(count.get() + 1));
            let source_result = if metadata.len() > super::MAX_INDEXED_SOURCE_BYTES {
                Err(std::io::Error::from(std::io::ErrorKind::InvalidData))
            } else {
                fs::read(&absolute)
            };
            let Ok(source) = source_result else {
                verified_fingerprints.remove(&relative);
                invalid_sources.push((
                    relative,
                    Hash32(*blake3::hash(b"CGRX_TS_UNREADABLE_SOURCE").as_bytes()),
                ));
                continue;
            };
            let hash = Hash32(*blake3::hash(&source).as_bytes());
            if ts_files.get(&relative).map(|stored| stored.source_hash) != Some(hash) {
                verified_fingerprints.remove(&relative);
                invalid_sources.push((relative, hash));
            } else {
                verified_fingerprints.insert(relative, fingerprint);
            }
            continue;
        }
        if !reuse && let Some(cache) = &mut cache {
            cache.remaining.insert(relative.clone());
        }
        verified_fingerprints.remove(&relative);
        let nested =
            crosses_nested_git_boundary(root, Path::new(&relative), &mut nested_boundary_cache);
        let source = if !plain
            || metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.len() > super::MAX_INDEXED_SOURCE_BYTES
            || nested
        {
            b"CGRX_TS_UNSUPPORTED_PATH_KIND".to_vec()
        } else {
            // Recheck plain path, size and nested repo boundaries above even
            // on a hit. Never certify a failed read or an unsupported path.
            let stamp = source_fingerprint(&metadata);
            if let Some((previous, hash)) = cache.as_ref().and_then(|c| c.blockers.get(&relative))
                && *previous == stamp
                && ts_files
                    .get(&relative)
                    .is_some_and(|f| f.inventory_only && f.source_hash == *hash)
                && path_hashes.get(&relative) == Some(hash)
            {
                continue;
            }
            #[cfg(test)]
            BLOCKER_READS.with(|count| count.set(count.get() + 1));
            match fs::read(&absolute) {
                Ok(bytes) => {
                    if !reuse
                        && let Some(cache) = &mut cache
                        && let Some(f) = ts_files.get(&relative)
                    {
                        cache
                            .blockers
                            .insert(relative.clone(), (stamp, f.source_hash));
                    }
                    bytes
                }
                Err(_) => b"CGRX_TS_UNREADABLE_SOURCE".to_vec(),
            }
        };
        // Files discovered only through the filesystem (including ignored and
        // post-status races) are presence blockers, never traversable proof.
        let hash = Hash32(*blake3::hash(&source).as_bytes());
        let current = ts_files.get(&relative);
        if current.map(|stored| stored.source_hash) != Some(hash) {
            let facts = inventory_facts(&relative, &source);
            let inventory_only = current.is_none_or(|stored| stored.inventory_only);
            files_delta.insert(
                relative.clone(),
                Some(StoredTsFileFacts {
                    source_hash: hash,
                    facts,
                    inventory_only,
                }),
            );
            hash_delta.insert(relative.clone(), Some(hash));
        }
    }
    // Configs read during discovery must still equal the bytes inventoried in
    // this pass; a race invalidates proof rather than retargeting stale candidates.
    ts_config::validate_final(
        root,
        &mut configs,
        |path| match hash_delta.get(path) {
            Some(new) => *new,
            None => path_hashes.get(path).copied(),
        },
        &config_witness,
        |p| {
            // Dependency files were capped at 1 MiB during collection; a
            // replacement that grew past that is a hash mismatch, not a read.
            let metadata = fs::metadata(p)?;
            if metadata.len() > 1024 * 1024 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "TS config dependency exceeds 1 MiB",
                ));
            }
            fs::read(p)
        },
    );
    let configs = (configs != *original_configs).then_some(configs);
    let changed = configs.is_some() || !hash_delta.is_empty() || !files_delta.is_empty();
    if changed || !invalid_sources.is_empty() || directory_cache.replaced {
        *probes = None;
    } else if !reuse && let Some(cache) = cache {
        cache.directories = directory_cache
            .entries
            .into_iter()
            .map(|(path, (stamp, _))| (path, stamp))
            .collect();
    }
    TsInventoryPlan {
        changed,
        invalid_sources,
        path_hashes: hash_delta,
        ts_files: files_delta,
        configs,
    }
}

// Pass-local only: do not retain filesystem absence/presence across refreshes.
#[derive(Default)]
pub(super) struct TsDirectoryCache {
    entries: BTreeMap<PathBuf, (SourceFingerprint, BTreeSet<std::ffi::OsString>)>,
    // A later lookup witnessed a different directory during this pass.
    // Its final identity cannot certify earlier source paths for reuse.
    replaced: bool,
}

impl TsDirectoryCache {
    fn contains_exact(&mut self, directory: &Path, name: &std::ffi::OsStr) -> bool {
        let Ok(metadata) = fs::symlink_metadata(directory) else {
            self.replaced |= self.entries.remove(directory).is_some();
            return false;
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            self.replaced |= self.entries.remove(directory).is_some();
            return false;
        }
        let fingerprint = source_fingerprint(&metadata);
        if let Some((cached, names)) = self.entries.get(directory)
            && *cached == fingerprint
        {
            return names.contains(name);
        }
        self.replaced |= self.entries.remove(directory).is_some();
        #[cfg(test)]
        DIRECTORY_READS.with(|count| count.set(count.get() + 1));
        let Ok(entries) = fs::read_dir(directory) else {
            return false;
        };
        let names: std::io::Result<BTreeSet<_>> = entries
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect();
        let Ok(names) = names else {
            return false;
        };
        // An enumeration racing with a directory update cannot prove identity.
        if !fs::symlink_metadata(directory)
            .is_ok_and(|after| source_fingerprint(&after) == fingerprint)
        {
            return false;
        }
        let exact = names.contains(name);
        self.entries
            .insert(directory.to_path_buf(), (fingerprint, names));
        exact
    }
}

pub(super) fn ts_path_is_plain(root: &Path, relative: &Path, cache: &mut TsDirectoryCache) -> bool {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        if !cache.contains_exact(&current, name) {
            return false;
        }
        current.push(name);
        let Ok(metadata) = fs::symlink_metadata(&current) else {
            return false;
        };
        if metadata.file_type().is_symlink() {
            return false;
        }
    }
    true
}

pub(super) fn remove_path(stored: &mut StoredIndex, path: &str) {
    stored.path_hashes.remove(path);
    stored.rust_files.remove(path);
    stored.python_files.remove(path);
    stored.ts_files.remove(path);
    stored.ts_resolution_configs.remove(path);
    stored.coverage.stale_paths.retain(|stale| stale != path);
    if Path::new(path)
        .file_name()
        .is_some_and(|name| name == "Cargo.toml")
    {
        let dir = Path::new(path)
            .parent()
            .unwrap_or(Path::new(""))
            .to_string_lossy();
        stored.cargo_manifests.remove(dir.as_ref());
    }
    stored.documents.retain(|document| document.path != path);
    stored
        .coverage
        .parser_error_ranges
        .retain(|range| range.path != path);
    let prefix = format!("{path}:");
    stored
        .coverage
        .dynamic_dispatch
        .retain(|location| !location.starts_with(&prefix));
}

pub(super) fn source_fingerprint(metadata: &fs::Metadata) -> SourceFingerprint {
    SourceFingerprint {
        device: metadata.dev(),
        inode: metadata.ino(),
        length: metadata.size(),
        modified_seconds: metadata.mtime(),
        modified_nanoseconds: metadata.mtime_nsec(),
        changed_seconds: metadata.ctime(),
        changed_nanoseconds: metadata.ctime_nsec(),
    }
}

#[cfg(test)]
mod inventory_plan_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static ID: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "cgrx-inventory-plan-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            fs::write(root.join("main.ts"), SOURCE).unwrap();
            fs::write(root.join("worker.ts"), "export function target() {}\n").unwrap();
            Self(root)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    const SOURCE: &str = "import { target } from './worker'; export function caller(){target();}";
    fn inventory(
        root: &Path,
    ) -> (
        BTreeMap<String, Hash32>,
        BTreeMap<String, StoredTsFileFacts>,
        BTreeMap<String, TsResolutionConfig>,
    ) {
        let hash = Hash32(*blake3::hash(SOURCE.as_bytes()).as_bytes());
        let mut hashes = BTreeMap::from([("main.ts".to_owned(), hash)]);
        let mut files = BTreeMap::from([(
            "main.ts".to_owned(),
            StoredTsFileFacts {
                source_hash: hash,
                facts: TsFileFacts::parse("main.ts", SOURCE.as_bytes()),
                inventory_only: false,
            },
        )]);
        let mut configs = BTreeMap::new();
        scan_ts_inventory(root, &mut hashes, &mut files, &mut configs).unwrap();
        (hashes, files, configs)
    }
    fn assert_borrowed(plan: &TsInventoryPlan) {
        assert!(plan.path_hashes.is_empty(), "unchanged hashes were copied");
        assert!(
            plan.ts_files.is_empty(),
            "unchanged declaration ledger was copied"
        );
        assert!(
            plan.configs.is_none(),
            "unchanged configuration was replaced"
        );
    }
    #[test]
    fn missing_siblings_share_a_directory_check_and_detect_new_candidates() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let (hashes, files, configs) = inventory(root);
        let mut probes = None;
        let mut proofs = BTreeMap::new();
        assert!(
            !plan_with_probes(root, &hashes, &files, &configs, &mut proofs, &mut probes).changed
        );
        let cache = probes.as_ref().unwrap();
        assert!(cache.valid(root));
        assert!(!cache.missing.iter().any(|p| p == "worker.tsx"));
        fs::write(root.join("worker.tsx"), "export const target=1;").unwrap();
        assert!(!cache.valid(root));
        let plan = plan_with_probes(root, &hashes, &files, &configs, &mut proofs, &mut probes);
        assert!(plan.ts_files.contains_key("worker.tsx"));
    }

    #[test]
    fn warm_inventory_rechecks_blockers_without_reading_unchanged_bytes() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let (hashes, files, configs) = inventory(root);
        assert!(files["worker.ts"].inventory_only);
        let mut probes = None;
        let mut proofs = BTreeMap::new();
        let mut refresh =
            || plan_with_probes(root, &hashes, &files, &configs, &mut proofs, &mut probes);
        BLOCKER_READS.set(0);
        assert!(!refresh().changed);
        assert_eq!(BLOCKER_READS.get(), 1);
        assert!(!refresh().changed);
        assert_eq!(BLOCKER_READS.get(), 1);
        let path = root.join("worker.ts");
        fs::write(&path, "export function rename() {}\n").unwrap();
        assert!(refresh().changed);
        assert_eq!(BLOCKER_READS.get(), 2);
        fs::remove_file(path).unwrap();
        assert!(refresh().changed);
    }

    #[test]
    fn unchanged_inventory_returns_no_map_replacements() {
        let fixture = Fixture::new();
        let (hashes, files, configs) = inventory(&fixture.0);
        let mut proofs = BTreeMap::new();
        for _ in 0..2 {
            let plan = plan_ts_inventory_cached(&fixture.0, &hashes, &files, &configs, &mut proofs);
            assert!(!plan.changed);
            assert!(plan.invalid_sources.is_empty());
            assert_borrowed(&plan);
        }
    }
    #[test]
    fn discarded_inventory_edit_preserves_inputs_and_can_be_planned_again() {
        let fixture = Fixture::new();
        let (hashes, files, configs) = inventory(&fixture.0);
        let before = (hashes.clone(), files.clone(), configs.clone());
        fs::write(
            fixture.0.join("worker.ts"),
            "export function changed() {}\n",
        )
        .unwrap();
        let mut proofs = BTreeMap::new();
        let first = plan_ts_inventory_cached(&fixture.0, &hashes, &files, &configs, &mut proofs);
        assert!(first.changed);
        assert_eq!(
            first
                .path_hashes
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["worker.ts"]
        );
        assert_eq!(
            first
                .ts_files
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["worker.ts"]
        );
        assert!(first.invalid_sources.is_empty());
        assert_eq!(
            (&hashes, &files, &configs),
            (&before.0, &before.1, &before.2)
        );
        let second = plan_ts_inventory_cached(&fixture.0, &hashes, &files, &configs, &mut proofs);
        assert_eq!(first.path_hashes, second.path_hashes);
        assert_eq!(first.ts_files, second.ts_files);
        let (mut actual_hashes, mut actual_files, mut actual_configs) = before;
        second.apply(&mut actual_hashes, &mut actual_files, &mut actual_configs);
        let next = plan_ts_inventory_cached(
            &fixture.0,
            &actual_hashes,
            &actual_files,
            &actual_configs,
            &mut proofs,
        );
        assert!(!next.changed);
        assert_borrowed(&next);
    }
    #[test]
    fn missing_inventory_target_is_removed_only_on_apply() {
        let fixture = Fixture::new();
        let (mut hashes, mut files, mut configs) = inventory(&fixture.0);
        assert!(files["worker.ts"].inventory_only);
        fs::remove_file(fixture.0.join("worker.ts")).unwrap();
        let plan =
            plan_ts_inventory_cached(&fixture.0, &hashes, &files, &configs, &mut BTreeMap::new());
        assert!(plan.changed && plan.invalid_sources.is_empty());
        assert!(files.contains_key("worker.ts") && hashes.contains_key("worker.ts"));
        let (changed, invalid) = plan.apply(&mut hashes, &mut files, &mut configs);
        assert!(changed && invalid.is_empty());
        assert!(!files.contains_key("worker.ts") && !hashes.contains_key("worker.ts"));
    }
    #[test]
    fn changed_proven_source_is_reported_without_replacing_published_maps() {
        let fixture = Fixture::new();
        let (hashes, files, configs) = inventory(&fixture.0);
        let mut proofs = BTreeMap::new();
        let original = plan_ts_inventory_cached(&fixture.0, &hashes, &files, &configs, &mut proofs);
        assert_borrowed(&original);
        let source = "export function replacement() {}\n";
        fs::write(fixture.0.join("main.ts"), source).unwrap();
        let plan = plan_ts_inventory_cached(&fixture.0, &hashes, &files, &configs, &mut proofs);
        assert_eq!(
            plan.invalid_sources,
            vec![(
                "main.ts".to_owned(),
                Hash32(*blake3::hash(source.as_bytes()).as_bytes())
            )]
        );
        assert_borrowed(&plan);
        assert_ne!(hashes["main.ts"], plan.invalid_sources[0].1);
    }
}
