//! Scope review diagnostics to the edit without changing graph evidence.
use super::*;

type Site = (usize, usize, u8);
pub(super) type Locations = BTreeMap<String, BTreeSet<Site>>;

pub(super) fn locations(
    coverage: &CoverageMetadata,
    paths: Option<&BTreeSet<String>>,
) -> Locations {
    let mut result = Locations::new();
    let mut budget = RuntimeConfig::default().max_documents;
    let mut add = |path: &str, site| {
        if paths.is_none_or(|p| p.contains(path)) {
            if budget == 0 {
                return false;
            }
            budget -= 1;
            result.entry(path.to_owned()).or_default().insert(site);
        }
        true
    };
    for r in &coverage.parser_error_ranges {
        if !add(&r.path, (r.start, r.end, GAP_PARSER)) {
            return Locations::new();
        }
    }
    for location in &coverage.dynamic_dispatch {
        let span = location
            .rsplit_once(':')
            .and_then(|(_, s)| s.split_once('-'))
            .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
        let (start, end) = span.unwrap_or((usize::MAX, usize::MAX));
        if !add(dynamic_dispatch_path(location), (start, end, GAP_DYNAMIC)) {
            return Locations::new();
        }
    }
    result
}

#[derive(Default)]
pub(super) struct Report {
    // Absent if site collection did not run or exceeded its budget.
    dynamic_sites: Option<usize>,
    unchanged_dynamic: usize,
    unchanged_parser: usize,
    reparsed: usize,
    cleared: BTreeSet<String>,
}
impl Report {
    pub(super) fn page(
        &self,
        changed: &BTreeSet<String>,
        gaps: &BTreeSet<(String, String)>,
        offset: usize,
        limit: usize,
    ) -> Value {
        let cleared: BTreeSet<_> = changed
            .iter()
            .skip(offset)
            .take(limit)
            .chain(gaps.iter().skip(offset).take(limit).map(|(p, _)| p))
            .filter(|p| self.cleared.contains(*p))
            .collect();
        json!({"remaining_dynamic":self.dynamic_sites.map(|n| n - self.unchanged_dynamic),
            "unchanged_dynamic":self.unchanged_dynamic,"unchanged_parser":self.unchanged_parser,
            "reparsed":self.reparsed,"cleared_parser_paths":cleared})
    }
}

pub(super) fn scope(
    root: &Path,
    baseline: &RiskBaseline,
    stored: &StoredIndex,
    changed: &BTreeSet<String>,
    current: &BTreeMap<(&str, &str), Vec<&StoredDocument>>,
    index: &mut CoverageGapIndex,
) -> Report {
    let mut report = Report::default();
    let candidates = locations(&stored.coverage, Some(changed));
    if candidates.is_empty() {
        return report;
    }
    let mut reader = EvidenceReader {
        root,
        hashes: &stored.path_hashes,
        cache: BTreeMap::new(),
        bytes_left: EVIDENCE_BYTES,
    };
    let mut remaining = RuntimeConfig::default().max_edges;
    let mut retries = if std::env::var("CGRX_AUTO_COMPILER").as_deref() == Ok("1") {
        4
    } else {
        0
    };
    let started = std::time::Instant::now();
    // A caller can be unchanged while the method it might invoke changed.
    // A spelling match is a reason to keep the warning, never proof of an edge.
    let previous = previous_definitions(baseline, changed);
    let mut edited = BTreeSet::new();
    for (&key, old) in &previous {
        if !current
            .get(&key)
            .is_some_and(|docs| unchanged_group(old, docs))
        {
            edited.insert(key.1);
        }
    }
    for &key in current.keys() {
        if changed.contains(key.0) && !previous.contains_key(&key) {
            edited.insert(key.1);
        }
    }
    let names: BTreeSet<_> = edited
        .into_iter()
        .flat_map(|s| s.split(|c: char| !c.is_alphanumeric() && c != '_'))
        .filter(|s| !s.is_empty())
        .collect();
    for (path, sites) in candidates {
        *report.dynamic_sites.get_or_insert(0) +=
            sites.iter().filter(|s| s.2 == GAP_DYNAMIC).count();
        let Some(flags) = index.by_path.get_mut(&path) else {
            continue;
        };
        if *flags & (GAP_STALE | GAP_EXCLUDED) != 0 || reader.line(&path, 0).is_none() {
            continue;
        }
        let source = reader.cache[&path].as_deref().unwrap();
        let mut active = sites.clone();
        if let Some(old_sites) = baseline.sites.get(&path) {
            for (&(file, name), old) in previous.range((path.as_str(), "")..) {
                if file != path {
                    break;
                }
                let Some(docs) = current.get(&(path.as_str(), name)) else {
                    continue;
                };
                if old.len() != docs.len() || (old.len() > 1 && !unchanged_group(old, docs)) {
                    continue;
                }
                for (old, doc) in old.iter().zip(docs) {
                    if doc.body_start >= doc.body_end
                        || doc.body_end > source.len()
                        || source[doc.body_start..doc.body_end] != *doc.search_text.as_bytes()
                        || old.body_hash != body_hash(doc)
                    {
                        continue;
                    }
                    for &(a, b, kind) in sites.range((doc.body_start, 0, 0)..(doc.body_end, 0, 0)) {
                        if remaining == 0 {
                            break;
                        }
                        remaining -= 1;
                        if b <= a || b > doc.body_end {
                            continue;
                        }
                        if kind == GAP_DYNAMIC
                            && (b - a > 4096
                                || std::str::from_utf8(&source[a..b]).map_or(true, |call| {
                                    call.split(|c: char| !c.is_alphanumeric() && c != '_')
                                        .any(|s| names.contains(s))
                                }))
                        {
                            continue;
                        }
                        let Some(end) = old.body_start.checked_add(b - doc.body_start) else {
                            continue;
                        };
                        let prior = (end - (b - a), end, kind);
                        if old_sites.contains(&prior) && active.remove(&(a, b, kind)) {
                            if kind == GAP_DYNAMIC {
                                report.unchanged_dynamic += 1
                            } else {
                                report.unchanged_parser += 1
                            }
                        }
                    }
                }
            }
        }
        if !active.iter().any(|s| s.2 == GAP_DYNAMIC) {
            *flags &= !GAP_DYNAMIC;
        }
        if *flags & GAP_PARSER == 0 {
            continue;
        }
        let errors = active.iter().filter(|s| s.2 == GAP_PARSER).count();
        if errors > 0 && !retry(Path::new(&path), source, &sites) {
            if retries == 0
                || started.elapsed().as_secs() >= 4
                || !(path.ends_with(".ts") || path.ends_with(".tsx"))
            {
                continue;
            }
            retries -= 1;
            if !compiler_evidence::clean_typescript_syntax(root, &path, source) {
                continue;
            }
        }
        report.reparsed += errors;
        *flags &= !GAP_PARSER;
        report.cleared.insert(path);
    }
    report
}

// Retry only known grammar shapes. Never publish
// the temporary syntax tree or use it to create a call edge.
fn retry(path: &Path, source: &[u8], sites: &BTreeSet<Site>) -> bool {
    let Some(pack) = cgrx_languages::pack_for_source(path, source) else {
        return false;
    };
    let mut copy = source.to_vec();
    let mut casts = BTreeSet::new();
    if sites.iter().filter(|s| s.2 == GAP_PARSER).count() > 128 {
        return false;
    }
    let mut adjusted = false;
    for &(a, b, kind) in sites {
        if kind != GAP_PARSER {
            continue;
        }
        let Some(token) = source.get(a..b) else {
            return false;
        };
        match (pack.id(), token) {
            ("c", _) => {}
            ("cpp", _) => {
                adjusted |= cpp_annotation(source, &mut copy, a, b);
            }
            ("swift", b";") => copy[a] = b'\n',
            ("swift", _) => {
                let Some(span) = swift_cast(source, a).or_else(|| swift_cast(source, b)) else {
                    return false;
                };
                casts.insert(span);
            }
            _ => return false,
        }
    }
    for (start, end) in casts.into_iter().rev() {
        copy.insert(end, b')');
        copy.insert(start, b'(');
    }
    if let Ok(text) = std::str::from_utf8(&copy) {
        if pack.id() == "c"
            && let Some(expanded) = expand_loops(text)
        {
            copy = expanded.into_bytes();
        } else if pack.id() == "cpp" {
            let mut edits = BTreeSet::new();
            for &(a, _, kind) in sites {
                if kind != GAP_PARSER {
                    continue;
                }
                if text.get(a..).is_some_and(|s| s.starts_with("unsigned("))
                    && a > 0
                    && copy[a - 1] == b'('
                {
                    edits.insert((a, 8, "static_cast<unsigned>"));
                }
                let Some(before) = text.get(..a) else {
                    continue;
                };
                let line = before.rsplit('\n').next().unwrap_or("").trim_start();
                if line.starts_with("SIGNALSMITH_INLINE ") && line.len() <= 256 {
                    edits.insert((a - line.len(), "SIGNALSMITH_INLINE".len(), "inline"));
                }
            }
            for (at, len, replacement) in edits.into_iter().rev() {
                copy.splice(at..at + len, replacement.bytes());
                adjusted = true;
            }
        }
    }
    if matches!(pack.id(), "c" | "cpp")
        && let Ok(text) = std::str::from_utf8(&copy)
        && let Some((head, tail)) = text.rsplit_once("\n#ifdef ")
        && let Some((name, suffix)) = tail.split_once("\n}\n#endif\n")
        && !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && let Some((prefix, body)) =
            head.split_once(&format!("#ifdef {name}\nnamespace {name} {{\n#endif\n"))
        && (prefix.is_empty() || prefix.ends_with('\n'))
    {
        let cpp = Path::new("wrapper.cpp");
        return pack.syntax_clean(path, format!("{prefix}{body}\n{suffix}").as_bytes())
            && cgrx_languages::pack_for_path(cpp).is_some_and(|p| {
                p.syntax_clean(
                    cpp,
                    format!("{prefix}namespace {name} {{\n{body}\n}}\n{suffix}").as_bytes(),
                )
            });
    }
    if matches!(pack.id(), "c" | "cpp")
        && let Ok(text) = std::str::from_utf8(&copy)
        && let Some(variants) = guarded_syntax(text)
    {
        return variants.iter().all(|variant| {
            cgrx_languages::pack_for_source(path, variant.as_bytes())
                .is_some_and(|p| p.syntax_clean(path, variant.as_bytes()))
        });
    }
    (pack.id() != "cpp" || adjusted) && pack.syntax_clean(path, &copy)
}

// Only expand locally defined, fixed loop forms. Keep statements and bounds
// in the syntax check. No includes, recursive expansion or shell execution.
fn expand_loops(text: &str) -> Option<String> {
    if !text.contains("#define FOR(") {
        return None;
    }
    let mut typed = false;
    let mut simple = false;
    let mut output = String::with_capacity(text.len());
    let mut count = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            if trimmed.len() > 4096 {
                return None;
            }
            let directive = trimmed
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            match directive.as_str() {
                "#define FOR_T(type, i, start, end) for (type i = (start); i < (end); i++)"
                    if !typed =>
                {
                    typed = true
                }
                "#define FOR(i, min, max) for (size_t i = min; i < max; i++)" if !simple => {
                    simple = true
                }
                "#define FOR(i, start, end) FOR_T(size_t, i, start, end)" if typed && !simple => {
                    simple = true
                }
                _ if directive.starts_with("#undef FOR")
                    || directive.starts_with("#define FOR(")
                    || directive.starts_with("#define FOR_T(") =>
                {
                    return None;
                }
                _ => {}
            }
            output.push_str(line);
            continue;
        }
        let mut rest = line;
        while let Some((before, after)) = rest.split_once("FOR") {
            if !before.trim_end().ends_with([';', '{', '}']) && !before.trim().is_empty() {
                break;
            }
            let (name, tail) = after.split_once('(')?;
            let (args, tail) = tail.split_once(')')?;
            if args.len() > 256 || args.contains(['(', ';', '{', '}']) || count >= 128 {
                return None;
            }
            let args: Vec<_> = args.split(',').map(str::trim).collect();
            let (ty, var, start, end) = match (name.trim_end(), args.as_slice()) {
                ("", [v, a, b]) if simple => ("size_t", *v, *a, *b),
                ("_T", [t, v, a, b]) if typed => (*t, *v, *a, *b),
                _ => return None,
            };
            if [ty, var, start, end].contains(&"")
                || !var.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return None;
            }
            output.push_str(before);
            output.push_str(&format!(
                "for ({ty} {var} = ({start}); {var} < ({end}); {var}++)"
            ));
            count += 1;
            rest = tail;
        }
        output.push_str(rest);
    }
    (count > 0).then_some(output)
}

// Only split precise wrapper patterns. No preprocessor execution or include reads.
fn guarded_syntax(text: &str) -> Option<Vec<String>> {
    let open = "#ifdef __cplusplus\nextern \"C\" {\n#endif\n";
    let close = "\n#ifdef __cplusplus\n}\n#endif\n";
    if let Some((head, tail)) = text.split_once(close) {
        let (prefix, body, namespace) = if let Some((prefix, body)) = head.split_once(open) {
            (prefix, body, None)
        } else {
            let (prefix, body) =
                head.split_once("#elif defined(__cplusplus)\nextern \"C\" {\n#endif\n")?;
            let (prefix, decl) = prefix.rsplit_once("#ifdef ")?;
            let name = decl.lines().next()?;
            if name.is_empty()
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || decl != format!("{name}\nnamespace {name} {{\n")
            {
                return None;
            }
            (prefix, body, Some(name))
        };
        if !prefix.is_empty() && !prefix.ends_with('\n') {
            return None;
        }
        let mut variants = vec![
            format!("{prefix}{body}\n{tail}"),
            format!("{prefix}extern \"C\" {{\n{body}\n}}\n{tail}"),
        ];
        if let Some(name) = namespace {
            variants.push(format!("{prefix}namespace {name} {{\n{body}\n}}\n{tail}"));
        }
        return Some(variants);
    }
    // A directive in the middle of concatenated string literals.
    let (prefix, rest) = text.split_once("\"\n#ifdef ")?;
    let prefix = &text[..prefix.len() + 1];
    let (name, rest) = rest.split_once('\n')?;
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return None;
    }
    let (left, rest) = rest.split_once("\n#else\n")?;
    let (right, tail) = rest.split_once("\n#endif\n")?;
    if ![left, right]
        .iter()
        .all(|s| s.trim().starts_with('"') && !s.contains('#'))
    {
        return None;
    }
    Some(vec![
        format!("{prefix}\n{left}\n{tail}"),
        format!("{prefix}\n{right}\n{tail}"),
    ])
}

// C++ recovery can report both the declaration and a missing token inside it.
// Accept changes only if the entire translation unit parses after the retry.
fn cpp_annotation(source: &[u8], copy: &mut [u8], a: usize, b: usize) -> bool {
    for name in [b"PLUGIN_API".as_slice(), b"JUCE_CALLTYPE"] {
        if !source[..b].ends_with(name) || !(a == b || b - a == name.len()) {
            continue;
        }
        let start = b - name.len();
        if start == 0 || !(source[start - 1].is_ascii_whitespace() || source[start - 1] == b'*') {
            continue;
        }
        let Some(tail) = source.get(b..b.saturating_add(256).min(source.len())) else {
            continue;
        };
        let Some(open) = tail.iter().position(|c| *c == b'(') else {
            continue;
        };
        let id = tail[..open].trim_ascii();
        if id.is_empty() || !id.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            continue;
        }
        copy[start..b].fill(b' ');
        return true;
    }
    if a != b {
        return false;
    }
    let line = &source[..a];
    let last = line
        .rsplit(|c| matches!(c, b'\n' | b'{'))
        .next()
        .unwrap_or_default()
        .trim_ascii_start();
    if last.ends_with(b")")
        && last.starts_with(b"JUCE_DECLARE_NON_COPYABLE_WITH_LEAK_DETECTOR(")
        && source.get(a) == Some(&b'\n')
    {
        copy[a] = b';';
        return true;
    }
    // A missing token inside a braced default argument. Check the surrounding
    // declaration grammar only, never infer a default value or a type.
    let rest = source[a..].trim_ascii_start();
    if line.trim_ascii_end().ends_with(b"=")
        && rest.starts_with(b"{}")
        && matches!(rest[2..].trim_ascii_start().first(), Some(b',' | b')'))
    {
        let start = source.len() - rest.len();
        copy[start..start + 2].copy_from_slice(b"0 ");
        return true;
    }
    false
}

// Swift groups the conditional cast before nil coalescing. Make that grouping
// explicit for a member chain or a call, including a continued cast.
fn swift_cast(source: &[u8], at: usize) -> Option<(usize, usize)> {
    let prefix = &source[..at];
    let start = prefix
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |i| i + 1);
    let line = std::str::from_utf8(&prefix[start..]).ok()?;
    let (left, _) = line.split_once(" ?? ")?;
    let (operand, ty) = left.rsplit_once("as? ")?;
    if !operand.ends_with(char::is_whitespace)
        || ty.is_empty()
        || !ty.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return None;
    }
    let end = start + operand.len();
    let before = source[..end].trim_ascii_end();
    let expression = std::str::from_utf8(before.rsplit(|c| *c == b'\n').next()?)
        .ok()?
        .trim_start();
    let value = expression
        .split_once(" = ")
        .map_or(expression, |(_, rhs)| rhs);
    let member = if let Some((member, args)) = value.split_once('(') {
        let args = args.strip_suffix(')')?;
        if args.contains(['(', ')', ';', '{', '}']) || args.contains("//") {
            return None;
        }
        member
    } else {
        value
    };
    if member.is_empty()
        || !member
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.?".contains(&c))
    {
        return None;
    }
    Some((before.len() - value.len(), start + left.len()))
}
