//! Bind Swift dependencies by exact declaration spans in a file or closed module.
//! No Swift relation falls back to a global name or suffix lookup.

use std::collections::BTreeMap;

use cgrx_core::{ByteRange, ConfidenceClass, EdgeEvidence, Hash32, RelationKind, ResolverClass};

use super::{StoredArc, StoredDocument};

type Definitions<'a> = BTreeMap<(&'a str, usize, usize), Vec<&'a StoredDocument>>;

fn declaration<'a>(
    definitions: &Definitions<'a>,
    path: &str,
    span: ByteRange,
) -> Option<&'a StoredDocument> {
    if span.start >= span.end {
        return None;
    }
    let [definition] = definitions.get(&(path, span.start, span.end))?.as_slice() else {
        return None;
    };
    (definition
        .semantic_tags
        .iter()
        .any(|tag| tag == "SWIFT_DECLARATION")
        && definition.body_start <= definition.span_start
        && definition.span_end <= definition.body_end)
        .then_some(*definition)
}

pub(super) fn rebuild(
    documents: &[StoredDocument],
    path_hashes: &BTreeMap<String, Hash32>,
) -> Vec<StoredArc> {
    let mut definitions = Definitions::new();
    let mut by_path = BTreeMap::<&str, Vec<&StoredDocument>>::new();
    for definition in documents
        .iter()
        .filter(|document| document.path.ends_with(".swift") && document.provenance == "SYNTAX")
    {
        definitions
            .entry((
                definition.path.as_str(),
                definition.span_start,
                definition.span_end,
            ))
            .or_default()
            .push(definition);
        by_path
            .entry(&definition.path)
            .or_default()
            .push(definition);
    }

    let mut arcs = Vec::new();
    for dependency in documents
        .iter()
        .filter(|document| document.path.ends_with(".swift"))
    {
        let kind = match (
            dependency.provenance.as_str(),
            dependency.semantic_tags.as_slice(),
        ) {
            ("CALLS", [exact, swift]) if exact == "EXACT_CALL" && swift == "SWIFT_EXACT_CALL" => {
                RelationKind::Calls
            }
            ("REFERENCES", [reference, swift])
                if reference == "REFERENCES" && swift == "SWIFT_EXACT_REFERENCE" =>
            {
                RelationKind::References
            }
            _ => continue,
        };
        let Some(proof) = &dependency.ts_lexical_target else {
            continue;
        };
        let Some(source_hash) = path_hashes.get(dependency.path.as_str()).copied() else {
            continue;
        };
        if source_hash == Hash32([0; 32]) || dependency.span_start >= dependency.span_end {
            continue;
        }
        let Some(owner) = declaration(&definitions, &dependency.path, proof.caller) else {
            continue;
        };
        let Some(target) = declaration(&definitions, &dependency.path, proof.target) else {
            continue;
        };
        if target.qualified_name != dependency.qualified_name
            || target.text != dependency.qualified_name
            || owner.body_start > dependency.span_start
            || dependency.span_end > owner.body_end
        {
            continue;
        }

        // A nested declaration owns its sites. Corrupt proof metadata must not
        // silently assign a method's call to its enclosing type or extension.
        let mut nearest = by_path[dependency.path.as_str()]
            .iter()
            .filter(|candidate| {
                candidate.body_start <= dependency.span_start
                    && dependency.span_end <= candidate.body_end
            })
            .map(|candidate| (candidate.body_end - candidate.body_start, candidate.node_id))
            .collect::<Vec<_>>();
        nearest.sort_unstable();
        let Some((length, node)) = nearest.first().copied() else {
            continue;
        };
        if node != owner.node_id
            || nearest
                .get(1)
                .is_some_and(|(next_length, _)| *next_length == length)
        {
            continue;
        }

        arcs.push(StoredArc {
            source: owner.node_id,
            target: target.node_id,
            kind,
            evidence: Some(EdgeEvidence {
                path: dependency.path.to_string(),
                span: ByteRange::new(dependency.span_start, dependency.span_end),
                source_hash,
                resolver: ResolverClass::SyntaxExact,
                confidence: ConfidenceClass::Proven,
                assumptions: Vec::new(),
                counter_evidence: Vec::new(),
            }),
        });
    }
    arcs.extend(module_arcs(documents, path_hashes, &definitions));
    arcs
}

pub(super) const MODULE_INPUT: &str = "SWIFT_MODULE_INPUT";

pub(super) fn module_input(path: &str) -> bool {
    path.rsplit('/').next() == Some("Package.swift")
        || path.split('/').any(|component| component == "Sources")
}

// Accept only literal SwiftPM targets with default roots and complete file lists.
fn manifest_sources(source: &str) -> Option<Vec<Vec<String>>> {
    fn token(input: &mut &str, value: &str) -> Option<()> {
        let rest = input.trim_start().strip_prefix(value)?;
        if value.ends_with(|c: char| c.is_ascii_alphabetic())
            && rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            return None;
        }
        *input = rest;
        Some(())
    }
    fn quoted(input: &mut &str) -> Option<String> {
        token(input, "\"")?;
        let (value, rest) = input.split_once('"')?;
        if value.is_empty()
            || !value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/')
            })
        {
            return None;
        }
        *input = rest;
        Some(value.to_owned())
    }
    fn list<T>(input: &mut &str, mut item: impl FnMut(&mut &str) -> Option<T>) -> Option<Vec<T>> {
        token(input, "[")?;
        let mut items = Vec::new();
        loop {
            items.push(item(input)?);
            if token(input, "]").is_some() {
                return Some(items);
            }
            token(input, ",")?;
            if token(input, "]").is_some() {
                return Some(items);
            }
        }
    }

    let (tools, mut input) = source.split_once('\n')?;
    let version = tools.strip_prefix("// swift-tools-version:")?.trim();
    if !matches!(version.split('.').next(), Some("5" | "6"))
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    for value in [
        "import",
        "PackageDescription",
        "let",
        "package",
        "=",
        "Package",
        "(",
        "name",
        ":",
    ] {
        token(&mut input, value)?;
    }
    quoted(&mut input)?;
    for value in [",", "targets", ":"] {
        token(&mut input, value)?;
    }
    let mut names = std::collections::BTreeSet::new();
    let targets = list(&mut input, |input| {
        for value in [".", "target", "(", "name", ":"] {
            token(input, value)?;
        }
        let name = quoted(input)?;
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || !names.insert(name.clone())
        {
            return None;
        }
        for value in [",", "sources", ":"] {
            token(input, value)?;
        }
        let mut files = list(input, quoted)?;
        token(input, ")")?;
        files.sort();
        if files.windows(2).any(|pair| pair[0] == pair[1])
            || files.iter().any(|file| {
                !file.ends_with(".swift")
                    || file
                        .split('/')
                        .any(|component| component.is_empty() || component.starts_with('.'))
            })
        {
            return None;
        }
        Some(
            files
                .into_iter()
                .map(|file| format!("Sources/{name}/{file}"))
                .collect(),
        )
    })?;
    token(&mut input, ")")?;
    input.trim().is_empty().then_some(targets)
}

fn module_arcs(
    documents: &[StoredDocument],
    path_hashes: &BTreeMap<String, Hash32>,
    definitions: &Definitions<'_>,
) -> Vec<StoredArc> {
    use cgrx_languages::{Provenance, RelationKind as SwiftRelation, Span};

    let mut inputs = BTreeMap::<&str, Vec<&str>>::new();
    for document in documents
        .iter()
        .filter(|document| document.provenance == MODULE_INPUT)
    {
        let source = document.search_text.as_str();
        if path_hashes.get(document.path.as_str())
            == Some(&Hash32(*blake3::hash(source.as_bytes()).as_bytes()))
        {
            inputs
                .entry(document.path.as_str())
                .or_default()
                .push(source);
        }
    }

    let mut arcs = Vec::new();
    for (&manifest, sources) in &inputs {
        let [manifest_source] = sources.as_slice() else {
            continue;
        };
        let Some(targets) = manifest_sources(manifest_source) else {
            continue;
        };
        let Some(package) = manifest.strip_suffix("Package.swift") else {
            continue;
        };
        if path_hashes.keys().any(|path| {
            path.strip_prefix(package).is_some_and(|path| {
                path.starts_with("Package@swift-")
                    && path.ends_with(".swift")
                    && !path.contains('/')
            })
        }) {
            continue;
        }
        for files in targets {
            if files.len() < 2 {
                continue;
            }
            let mut source = String::new();
            let mut segments = Vec::new();
            let file_count = files.len();
            for file in files {
                let path = format!("{package}{file}");
                let [text] = inputs
                    .get(path.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                else {
                    break;
                };
                let start = source.len();
                if start + text.len() + 2 > 2 * 1024 * 1024 {
                    break;
                }
                source.push_str(text);
                segments.push((start, source.len(), path));
                source.push_str("\n\n");
            }
            // shortcut: reparse small closed targets as one lexical inventory, move to per-file facts if larger modules need this resolver.
            if segments.len() != file_count {
                continue;
            }
            let locate = |span: Span| {
                let index = segments.partition_point(|(start, _, _)| *start <= span.start);
                let (start, end, path) = segments.get(index.checked_sub(1)?)?;
                (span.end <= *end && span.start < span.end).then(|| {
                    (
                        path.as_str(),
                        ByteRange::new(span.start - start, span.end - start),
                    )
                })
            };
            let Ok(edges) = cgrx_languages::swift_module_dependencies(source.as_bytes()) else {
                continue;
            };
            for edge in edges {
                let Provenance::SwiftExact { owner, target } = edge.provenance else {
                    continue;
                };
                let kind = match edge.relation {
                    SwiftRelation::Calls => RelationKind::Calls,
                    SwiftRelation::References => RelationKind::References,
                    _ => continue,
                };
                let Some((path, site)) = locate(edge.span) else {
                    continue;
                };
                let Some((owner_path, owner)) = locate(owner) else {
                    continue;
                };
                let Some((target_path, target)) = locate(target) else {
                    continue;
                };
                if path != owner_path || path == target_path {
                    continue;
                }
                let Some(owner) = declaration(definitions, path, owner) else {
                    continue;
                };
                let Some(target) = declaration(definitions, target_path, target) else {
                    continue;
                };
                if owner.body_start > site.start || owner.body_end < site.end {
                    continue;
                }
                arcs.push(StoredArc {
                    source: owner.node_id,
                    target: target.node_id,
                    kind,
                    evidence: Some(EdgeEvidence {
                        path: path.into(),
                        span: site,
                        source_hash: path_hashes[path],
                        resolver: ResolverClass::SyntaxExact,
                        confidence: ConfidenceClass::Proven,
                        assumptions: Vec::new(),
                        counter_evidence: Vec::new(),
                    }),
                });
            }
        }
    }
    arcs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swift_proof_metadata_cannot_fall_back_to_a_matching_name() {
        let source = b"struct Value {}\nfunc target() {}\nfunc caller() { target() }\nfunc consume(_ value: Value) {}\n";
        let documents = super::super::extract_path("proof.swift", source)
            .unwrap()
            .documents;
        let hashes = BTreeMap::from([(
            "proof.swift".to_owned(),
            Hash32(*blake3::hash(source).as_bytes()),
        )]);
        for (kind, tag) in [
            ("CALLS", "SWIFT_EXACT_CALL"),
            ("REFERENCES", "SWIFT_EXACT_REFERENCE"),
        ] {
            let original = rebuild(&documents, &hashes);
            let relation = if kind == "CALLS" {
                RelationKind::Calls
            } else {
                RelationKind::References
            };
            assert_eq!(
                original.iter().filter(|edge| edge.kind == relation).count(),
                1,
                "{kind}: {original:?}"
            );
            for mutation in [
                "proof",
                "owner",
                "target",
                "tag",
                "declaration",
                "duplicate",
            ] {
                let mut changed = documents.clone();
                let index = changed
                    .iter()
                    .position(|document| document.provenance == kind)
                    .unwrap();
                let target = changed[index].ts_lexical_target.as_ref().unwrap().target;
                match mutation {
                    "proof" => changed[index].ts_lexical_target = None,
                    "owner" => {
                        changed[index]
                            .ts_lexical_target
                            .as_mut()
                            .unwrap()
                            .caller
                            .start += 1
                    }
                    "target" => {
                        changed[index]
                            .ts_lexical_target
                            .as_mut()
                            .unwrap()
                            .target
                            .start += 1
                    }
                    "tag" => changed[index].semantic_tags.retain(|value| value != tag),
                    "declaration" => changed
                        .iter_mut()
                        .find(|document| {
                            document.provenance == "SYNTAX"
                                && document.span_start == target.start
                                && document.span_end == target.end
                        })
                        .unwrap()
                        .semantic_tags
                        .clear(),
                    "duplicate" => {
                        let definition = changed
                            .iter()
                            .find(|document| {
                                document.provenance == "SYNTAX"
                                    && document.span_start == target.start
                                    && document.span_end == target.end
                            })
                            .unwrap()
                            .clone();
                        changed.push(definition);
                    }
                    _ => unreachable!(),
                }
                assert!(
                    !rebuild(&changed, &hashes)
                        .iter()
                        .any(|edge| edge.kind == relation),
                    "{kind}: {mutation}"
                );
            }
        }
        assert!(rebuild(&documents, &BTreeMap::new()).is_empty());
    }
}
