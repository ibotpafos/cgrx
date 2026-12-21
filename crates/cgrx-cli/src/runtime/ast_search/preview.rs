use super::*;
use crate::runtime::scan_helpers::matching_symbols;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    path: String,
    symbol: String,
    file_blake3: Hash32,
    kind: String,
    before: String,
    after: String,
    count: usize,
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::new("cgrx.invalid_arguments", message)
}

impl Runtime {
    pub fn structural_preview(
        &self,
        root: &Path,
        ops: Value,
        scope: &Scope,
    ) -> Result<Value, RuntimeError> {
        let edits: Vec<Edit> =
            serde_json::from_value(ops).map_err(|_| invalid("invalid edit schema"))?;
        if !(1..=16).contains(&edits.len()) {
            return Err(invalid("expected 1..16 edits"));
        }
        let mut files = BTreeMap::new();
        for edit in &edits {
            if !(1..=64).contains(&edit.count)
                || edit.before.is_empty()
                || edit.after.is_empty()
                || edit.before == edit.after
                || edit.before.len() > 4096
                || edit.after.len() > 4096
                || !matches!(
                    edit.kind.as_str(),
                    "identifier" | "string" | "number" | "call_expression"
                )
                || !path_in_scope(&edit.path, scope)
            {
                return Err(invalid("invalid or out-of-scope edit"));
            }
            files
                .entry(edit.path.as_str())
                .or_insert_with(Vec::new)
                .push(edit);
        }
        let mut bytes = 0;
        let mut rows = Vec::new();
        let mut hashes = BTreeMap::new();
        for (path, operations) in files {
            let hash = *self
                .stored
                .path_hashes
                .get(path)
                .ok_or_else(|| invalid("unknown edit path"))?;
            let src =
                source(root, path, hash, &mut bytes)?.ok_or_else(|| invalid("source too large"))?;
            if bytes > MAX_PARSE_BYTES {
                return Err(invalid("edit parse budget exceeded"));
            }
            let language = IndexedLanguage::for_path(Path::new(path))
                .ok_or_else(|| invalid("unsupported language"))?;
            let tree = AstGrep::try_new(src.as_str(), language.clone())
                .map_err(|_| invalid("cannot parse source"))?;
            let node = tree.root();
            if node.dfs().any(|n| n.is_error() || n.is_missing()) {
                return Err(invalid("source has syntax errors"));
            }
            let mut selected = Vec::new();
            for op in operations {
                if op.file_blake3 != hash {
                    return Err(invalid("stale file hash"));
                }
                let defs = matching_symbols(&self.stored, &op.symbol, Some(path));
                let [d] = defs.as_slice() else {
                    return Err(invalid("expected a unique scoped symbol"));
                };
                if d.qualified_name.as_str() != op.symbol {
                    return Err(invalid("symbol case mismatch"));
                }
                if op.kind == "identifier"
                    && node
                        .dfs()
                        .any(|n| n.kind() == "identifier" && n.text() == op.after)
                {
                    return Err(invalid("replacement identifier already exists"));
                }
                let mut count = 0;
                for hit in node.dfs() {
                    let r = hit.range();
                    if r.start < d.body_start
                        || r.end > d.body_end
                        || r.len() != op.before.len()
                        || hit.kind() != op.kind
                        || hit.text() != op.before
                    {
                        continue;
                    }
                    count += 1;
                    if count > op.count || selected.len() + rows.len() >= 64 {
                        return Err(invalid("unexpected match count"));
                    }
                    selected.push((r, op));
                }
                if count != op.count {
                    return Err(invalid("unexpected match count"));
                }
            }
            selected.sort_by_key(|(r, _)| r.start);
            if selected.windows(2).any(|w| w[0].0.end > w[1].0.start) {
                return Err(invalid("overlapping edits"));
            }
            let mut updated = src.clone();
            for (r, op) in selected.iter().rev() {
                updated.replace_range(r.clone(), &op.after);
                rows.push(json!({"path":path,"start":r.start,"end":r.end,"after":op.after}));
            }
            let checked = AstGrep::try_new(updated.as_str(), language)
                .map_err(|_| invalid("cannot parse result"))?;
            let parsed = checked.root();
            if parsed.dfs().any(|n| n.is_error() || n.is_missing()) {
                return Err(invalid("edit introduces syntax errors"));
            }
            let mut delta = 0isize;
            for (range, op) in selected {
                let start = range
                    .start
                    .checked_add_signed(delta)
                    .ok_or_else(|| invalid("invalid offset"))?;
                if !parsed
                    .dfs()
                    .any(|n| n.range() == (start..start + op.after.len()) && n.kind() == op.kind)
                {
                    return Err(invalid("replacement must remain one node of the same kind"));
                }
                delta += op.after.len() as isize - range.len() as isize;
            }
            hashes.insert(
                path,
                json!({"before":hash,"after":Hash32(*blake3::hash(updated.as_bytes()).as_bytes())}),
            );
        }
        Ok(
            json!({"snapshot":self.snapshot(),"applied":false,"files":hashes,"replacements":rows,"syntax_checked":true}),
        )
    }
}
