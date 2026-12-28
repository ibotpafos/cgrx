//! `o200k_base` token budgeting, LRU pagination handles, and optional saved workflows.

use cgrx_capsule::Tokenizer;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_RETAINED_PAGES: usize = 8;
pub const MIN_BUDGET: usize = 256;
pub const DEFAULT_BUDGET: usize = 1200;
pub const MAX_BUDGET: usize = 8000;
const MAX_WORKFLOW_BYTES: usize = 32 * 1024;

pub struct Budgeter {
    tokenizer: Option<Tokenizer>,
    pages: VecDeque<(String, String)>,
    next_handle_id: u64,
    workflow_dir: Option<PathBuf>,
}

impl Budgeter {
    pub fn new(workflow_dir: Option<PathBuf>) -> Result<Self, String> {
        if let Some(dir) = &workflow_dir {
            ensure_private_dir(dir)?;
        }
        Ok(Self {
            tokenizer: None,
            pages: VecDeque::new(),
            next_handle_id: 1,
            workflow_dir,
        })
    }

    pub fn clear_handles(&mut self) {
        self.pages.clear();
    }

    fn tokenizer(&mut self) -> Result<Tokenizer, String> {
        if let Some(tok) = self.tokenizer {
            return Ok(tok);
        }
        let tok = Tokenizer::o200k_base().map_err(|e| e.to_string())?;
        self.tokenizer = Some(tok);
        Ok(tok)
    }

    pub fn count_tokens(&mut self, text: &str) -> Result<usize, String> {
        Ok(self.tokenizer()?.count(text) as usize)
    }

    fn retain(&mut self, text: String) -> String {
        let id = self.next_handle_id;
        self.next_handle_id += 1;
        let mut hasher = Sha256::new();
        hasher.update(id.to_le_bytes());
        hasher.update(text.as_bytes());
        let digest = hasher.finalize();
        let handle = format!(
            "h_{id}_{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3]
        );
        self.pages.push_back((handle.clone(), text));
        while self.pages.len() > MAX_RETAINED_PAGES {
            self.pages.pop_front();
        }
        handle
    }

    /// Return `data` directly if within `budget` tokens, otherwise retain and return page 0.
    pub fn fit_or_page(&mut self, data: Value, budget: usize) -> Result<Value, String> {
        let serialized = serde_json::to_string(&data).map_err(|e| e.to_string())?;
        // Every BPE token encodes at least 1 UTF-8 byte, so len <= budget guarantees fit
        // without loading or running the o200k_base tokenizer.
        if serialized.len() <= budget || self.count_tokens(&serialized)? <= budget {
            return Ok(data);
        }
        let handle = self.retain(serialized);
        self.read_page(&handle, 0, budget)
    }

    /// Read a slice of a retained page handle starting at UTF-8 byte `offset`.
    pub fn read_page(
        &mut self,
        handle: &str,
        offset: usize,
        budget: usize,
    ) -> Result<Value, String> {
        let source = self
            .pages
            .iter()
            .find_map(|(k, v)| (k == handle).then_some(v.as_str()))
            .ok_or_else(|| "invalid_page".to_owned())?
            .to_owned();
        if offset >= source.len() || !source.is_char_boundary(offset) {
            return Err("invalid_page".to_owned());
        }
        let original: Value = serde_json::from_str(&source).unwrap_or_else(|_| json!({}));
        let partial = original
            .get("partial")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let error = original.get("error").cloned();

        let remaining = source.len() - offset;
        let mut length = remaining.min(budget.saturating_mul(4));
        while length > 0 {
            while length > 0 && !source.is_char_boundary(offset + length) {
                length -= 1;
            }
            if length == 0 {
                break;
            }
            let next = offset + length;
            let mut part = json!({
                "handle": handle,
                "offset": offset,
                "truncated": true,
                "next": if next < source.len() { Value::from(next) } else { Value::Null },
                "json": &source[offset..next],
                "partial": partial,
            });
            if let Some(err) = &error {
                part["error"] = err.clone();
            }
            if next < source.len() {
                part["reasons"] = json!(["output_budget"]);
                part["next_action"] = json!("read_handle");
            }
            let encoded = serde_json::to_string(&part).map_err(|e| e.to_string())?;
            if encoded.len() <= budget || self.count_tokens(&encoded)? <= budget {
                return Ok(part);
            }
            length = (length * 7) / 10;
        }
        Err("budget_too_small".to_owned())
    }

    pub fn save_workflow(&self, name: &str, code: &str) -> Result<(), String> {
        let dir = self
            .workflow_dir
            .as_ref()
            .ok_or_else(|| "workflow_store_not_configured".to_owned())?;
        let path = workflow_path(dir, name)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| "workflow_exists".to_owned())?;
        file.write_all(code.as_bytes())
            .map_err(|e| format!("workflow_write_failed: {e}"))?;
        Ok(())
    }

    pub fn load_workflow(&self, name: &str) -> Result<String, String> {
        let dir = self
            .workflow_dir
            .as_ref()
            .ok_or_else(|| "workflow_store_not_configured".to_owned())?;
        let path = workflow_path(dir, name)?;
        let meta = fs::symlink_metadata(&path).map_err(|_| "invalid_workflow".to_owned())?;
        if !meta.is_file() || meta.len() as usize > MAX_WORKFLOW_BYTES {
            return Err("invalid_workflow".to_owned());
        }
        fs::read_to_string(&path).map_err(|_| "invalid_workflow".to_owned())
    }

    #[must_use]
    pub fn list_workflows(&self, query: &str) -> Vec<String> {
        let Some(dir) = &self.workflow_dir else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let q = query.to_ascii_lowercase();
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|n| n.strip_suffix(".js").map(ToOwned::to_owned))
            .filter(|n| q.is_empty() || n.to_ascii_lowercase().contains(&q))
            .collect();
        names.sort();
        names
    }
}

fn workflow_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || name.len() > 48
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("invalid_workflow".to_owned());
    }
    Ok(dir.join(format!("{name}.js")))
}

pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("failed to create workflow store: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to secure workflow store: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paginates_oversize_json_and_reassembles_cleanly() {
        let mut budgeter = Budgeter::new(None).unwrap();
        let big = json!({
            "result": (0..200).map(|i| format!("symbol_name_{i}_long_identifier")).collect::<Vec<_>>(),
            "partial": true,
            "calls": 1
        });
        let first = budgeter.fit_or_page(big.clone(), 256).unwrap();
        assert_eq!(first["truncated"], true);
        assert_eq!(first["partial"], true);
        let handle = first["handle"].as_str().unwrap().to_owned();
        let mut combined = first["json"].as_str().unwrap().to_owned();
        let mut next = first["next"].as_u64();
        while let Some(offset) = next {
            let page = budgeter.read_page(&handle, offset as usize, 256).unwrap();
            assert_eq!(page["partial"], true);
            combined.push_str(page["json"].as_str().unwrap());
            next = page["next"].as_u64();
        }
        let parsed: Value = serde_json::from_str(&combined).unwrap();
        assert_eq!(parsed, big);
    }
}
