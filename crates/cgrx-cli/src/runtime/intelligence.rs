//! A generation owns one bounded packet cache. Only graph metadata goes to disk.
use super::{
    Runtime, RuntimeError,
    scan_helpers::{matching_symbols, path_documents},
};
use cgrx_core::{Hash32, Scope};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub(super) struct Cache {
    packets: Mutex<VecDeque<(String, Value, bool)>>,
    busy: AtomicBool,
}

fn key(task: &str, scope: &Scope) -> String {
    blake3::hash(json!([task, scope]).to_string().as_bytes())
        .to_hex()
        .to_string()
}

impl Cache {
    fn get(&self, key: &str) -> Option<(Value, bool)> {
        let mut rows = self.packets.lock().ok()?;
        let row = rows.iter_mut().find(|r| r.0 == key)?;
        Some((row.1.clone(), std::mem::take(&mut row.2)))
    }
    fn put(&self, key: String, value: Value, predicted: bool) {
        if let Ok(mut rows) = self.packets.lock()
            && !rows.iter().any(|r| r.0 == key)
        {
            rows.push_front((key, value, predicted));
            rows.truncate(12);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Fact {
    path: String,
    symbol: String,
    hash: Hash32,
    scope: String,
    tests: Vec<String>,
    related: Vec<String>,
    visits: u32,
}

impl Runtime {
    fn packet(&self, task: &str, scope: &Scope) -> Result<Value, RuntimeError> {
        let mut v = self.prepare_mcp_task_context(task, scope)?;
        v.as_object_mut().unwrap().remove("vector_index");
        for def in v["definitions"].as_array_mut().unwrap() {
            if let Some(hash) = self.stored.path_hashes.get(def["path"].as_str().unwrap()) {
                def["file_blake3"] = json!(hash);
            }
        }
        Ok(v)
    }

    fn remember(&self, v: &Value, scope: &Scope, related: &mut [String]) -> io::Result<Value> {
        let dir = self.state_root.join(".cgrx");
        let lock = File::open(&dir)?;
        lock.try_lock()
            .map_err(|_| io::Error::other("brain busy"))?;
        let file = dir.join("project-brain-v1.json");
        let mut facts: VecDeque<Fact> = match file.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= 1_048_576 => {
                serde_json::from_slice(&std::fs::read(&file)?)?
            }
            Ok(_) => return Err(io::Error::other("invalid brain file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => VecDeque::new(),
            Err(e) => return Err(e),
        };
        let scope = key("", scope);
        let mut known = 0;
        let mut updates = Vec::new();
        for (i, d) in v["definitions"].as_array().unwrap().iter().enumerate() {
            let path = d["path"].as_str().unwrap();
            let symbol = d["symbol"].as_str().unwrap();
            let Some(&hash) = self.stored.path_hashes.get(path) else {
                continue;
            };
            let tests: Vec<String> = ["tests", "test_hints"]
                .iter()
                .flat_map(|k| v[*k].as_array().into_iter().flatten())
                .filter(|t| t["definition"] == i)
                .filter_map(|t| t["path"].as_str().map(str::to_owned))
                .take(4)
                .collect();
            let links: Vec<String> = ["dependencies", "callers"]
                .iter()
                .flat_map(|k| v[*k].as_array().into_iter().flatten())
                .filter(|row| row["definition"] == i)
                .filter_map(|row| row["symbol"].as_str().map(str::to_owned))
                .take(12)
                .collect();
            let mut visits = 1;
            if let Some(pos) = facts
                .iter()
                .position(|f| f.scope == scope && f.path == path && f.symbol == symbol)
            {
                let prior = facts.remove(pos).unwrap();
                if prior.hash == hash && prior.tests == tests && prior.related == links {
                    known += 1;
                    visits = prior.visits.saturating_add(1);
                }
            }
            updates.push(Fact {
                path: path.to_owned(),
                symbol: symbol.to_owned(),
                hash,
                scope: scope.clone(),
                tests,
                related: links,
                visits,
            });
        }
        // History only ranks live graph candidates, never supplies source evidence.
        related.sort_by_cached_key(|name| {
            std::cmp::Reverse(
                facts
                    .iter()
                    .filter(|f| {
                        f.scope == scope
                            && f.symbol == *name
                            && self.stored.path_hashes.get(&f.path) == Some(&f.hash)
                    })
                    .map(|f| f.visits)
                    .max()
                    .unwrap_or_default(),
            )
        });
        let symbols: Vec<_> = updates
            .iter()
            .enumerate()
            .map(|(i, f)| {
                json!({
                    "definition":i,"visits":f.visits,"links":f.related.len(),"tests":f.tests.len()
                })
            })
            .collect();
        let mut changed = false;
        for fact in updates {
            changed = true;
            facts.push_front(fact);
        }
        facts.truncate(64);
        if changed {
            let tmp = tempfile::NamedTempFile::new_in(&dir)?;
            let bytes = serde_json::to_vec(&facts)?;
            if bytes.len() > 1_048_576 {
                return Err(io::Error::other("brain size limit"));
            }
            std::io::Write::write_all(&mut tmp.as_file(), &bytes)?;
            tmp.persist(file).map_err(|e| e.error)?;
        }
        Ok(json!({"known":known>0,"stored":changed,"matched":known,"symbols":symbols}))
    }

    pub fn intelligent_context(&self, task: &str, scope: &Scope) -> Result<Value, RuntimeError> {
        let cache = self.stored.intelligence.get_or_init(Default::default);
        let id = key(task, scope);
        let (mut value, source) = if let Some((v, predicted)) = cache.get(&id) {
            (v, if predicted { "predicted" } else { "hit" })
        } else {
            let v = self.packet(task, scope)?;
            if v["semantic"] == "exact" {
                cache.put(id, v.clone(), false);
            }
            (v, "miss")
        };
        value["context_cache"] = json!(source);
        let mut related = Vec::new();
        let defs = value["definitions"].as_array().unwrap();
        let mut add = |name: &str| {
            if related.len() < 8
                && !name.is_empty()
                && name.len() <= 128
                && !defs.iter().any(|d| d["symbol"] == name)
                && !related.iter().any(|n| n == name)
                && !matching_symbols(&self.stored, name, None).is_empty()
            {
                related.push(name.to_owned());
            }
        };
        for lane in ["dependencies", "callers"] {
            for row in value[lane].as_array().into_iter().flatten() {
                if let Some(name) = row["symbol"].as_str() {
                    add(name);
                }
            }
        }
        for d in defs {
            for doc in path_documents(&self.stored, d["path"].as_str().unwrap()) {
                if doc.provenance == "SYNTAX" {
                    add(&doc.qualified_name);
                }
            }
        }
        value["brain"] = self
            .remember(&value, scope, &mut related)
            .unwrap_or_else(|_| json!({"stored":false,"unavailable":true}));
        related.truncate(2);
        value["predictions"] = json!(related);
        let jobs: Vec<_> = related
            .into_iter()
            .filter(|s| {
                let id = key(s, scope);
                cache
                    .packets
                    .lock()
                    .is_ok_and(|rows| !rows.iter().any(|r| r.0 == id))
            })
            .collect();
        if !jobs.is_empty()
            && cache
                .busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let pin = self.pin_graph();
            let publication = self.graph_publication();
            let state = self.state_root.clone();
            let scope = scope.clone();
            let weak = Arc::downgrade(cache);
            let job = std::thread::Builder::new()
                .name("cgrx-predict".into())
                .spawn(move || {
                    let view = Runtime::quality_read_view(
                        &state,
                        pin,
                        publication,
                        Arc::new(AtomicBool::new(false)),
                    );
                    for name in jobs {
                        if weak.strong_count() == 0 {
                            return;
                        }
                        if let Ok(packet) = view.packet(&name, &scope)
                            && packet["semantic"] == "exact"
                            && let Some(cache) = weak.upgrade()
                        {
                            cache.put(key(&name, &scope), packet, true);
                        }
                    }
                    if let Some(cache) = weak.upgrade() {
                        cache.busy.store(false, Ordering::Release);
                    }
                });
            if job.is_err() {
                cache.busy.store(false, Ordering::Release);
            }
        }
        Ok(value)
    }
}
