//! Content-addressed E5 passages survive graph edits. Node IDs never do.
use super::{
    StoredDocument, StoredIndex,
    scan_helpers::syntax_document,
    task_semantic::{cosine, passage},
    task_terms::test_document,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

type Vector = Arc<[f32]>;
mod disk;
#[derive(Default)]
struct State {
    active: bool,
    generation: u64,
    phase: Option<&'static str>,
    cache: HashMap<blake3::Hash, Vector>,
    model: Option<blake3::Hash>,
    persisted: bool,
    rows: HashMap<u64, Vector>,
    nearest: HashMap<blake3::Hash, Vec<(usize, f32)>>,
    total: usize,
    reused: usize,
    computed: usize,
    elapsed_ms: u128,
}

#[derive(Default)]
pub(super) struct Functions(Arc<Mutex<State>>);
impl Functions {
    pub(super) fn cached(&self, key: &blake3::Hash) -> Option<Vec<f32>> {
        self.lock().cache.get(key).map(|row| row.to_vec())
    }

    pub(super) fn active(&self) -> bool {
        self.lock().active
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn invalidate(&mut self) {
        let mut state = self.lock();
        *state = State {
            active: state.active,
            generation: state.generation + 1,
            cache: std::mem::take(&mut state.cache),
            model: state.model,
            persisted: state.persisted,
            ..State::default()
        };
    }

    pub(super) fn start(&self, graph: &Arc<StoredIndex>, root: &Path) {
        let mut state = self.lock();
        if state.phase.is_some() {
            return;
        }
        state.active = true;
        state.phase = Some("building");
        let generation = state.generation;
        let worker = Self(self.0.clone());
        let graph = graph.clone();
        let path = root.join("function-vectors-v1.bin");
        if std::thread::Builder::new()
            .name("cgrx-function-vectors".into())
            .spawn(move || {
                let start = Instant::now();
                let result = worker.build(graph, generation, &path);
                let mut s = worker.lock();
                if s.generation == generation {
                    s.phase = Some(if result.is_ok() {
                        "ready"
                    } else {
                        "unavailable"
                    });
                    s.elapsed_ms = start.elapsed().as_millis();
                }
            })
            .is_err()
        {
            state.phase = Some("unavailable");
        }
    }

    fn build(&self, graph: Arc<StoredIndex>, generation: u64, path: &Path) -> io::Result<()> {
        let model_key = cgrx_store::code_model_key();
        let restore = self.lock().model != model_key;
        let mut groups = HashMap::new();
        for (i, doc) in graph.documents.iter().enumerate() {
            if i % 1024 == 0
                && (Arc::strong_count(&self.0) == 1 || self.lock().generation != generation)
            {
                return Ok(());
            }
            if doc.provenance != "SYNTAX"
                || test_document(doc)
                || !(doc.search_text.contains('(') || doc.search_text.contains("=>"))
                || syntax_document(&graph, doc.node_id).is_none()
            {
                continue;
            }
            let text = passage(doc);
            let key = blake3::hash(text.as_bytes());
            groups
                .entry(key)
                .or_insert_with(|| (text, Vec::new()))
                .1
                .push(doc.node_id);
        }
        drop(graph);
        let loaded = model_key
            .filter(|_| restore)
            .and_then(|key| disk::load(path, key).ok());
        let mut missing = Vec::new();
        {
            let mut s = self.lock();
            if s.generation != generation {
                return Ok(());
            }
            if restore {
                s.model = model_key;
                s.persisted = loaded.is_some();
                s.cache = loaded.unwrap_or_default();
            }
            let old_count = s.cache.len();
            s.cache.retain(|k, _| groups.contains_key(k));
            s.persisted &= old_count == s.cache.len() && old_count == groups.len();
            for (key, (text, ids)) in groups {
                s.total += ids.len();
                if let Some(vector) = s.cache.get(&key).cloned() {
                    s.reused += ids.len();
                    s.rows
                        .extend(ids.into_iter().map(|id| (id, vector.clone())));
                } else {
                    missing.push((key, text, ids));
                }
            }
        }
        if !missing.is_empty() {
            self.embed_missing(generation, &missing)?;
        }
        // A cache miss or a read-only state directory must never disable retrieval.
        if let Some(key) = model_key {
            let snapshot = {
                let s = self.lock();
                if s.generation != generation || s.persisted || s.rows.len() != s.total {
                    return Ok(());
                }
                s.cache.clone()
            };
            if let Ok(tmp) = disk::stage(path, key, &snapshot) {
                let mut s = self.lock();
                if s.generation == generation && cgrx_store::code_model_key() == Some(key) {
                    s.persisted = tmp.persist(path).is_ok();
                }
            }
        }
        Ok(())
    }

    fn embed_missing(
        &self,
        generation: u64,
        missing: &[(blake3::Hash, String, Vec<u64>)],
    ) -> io::Result<()> {
        let mut model = cgrx_store::CodeIndexWorker::start()?;
        for chunk in missing.chunks(64) {
            if Arc::strong_count(&self.0) == 1 || self.lock().generation != generation {
                break;
            }
            let texts: Vec<_> = chunk.iter().map(|(_, text, _)| text.clone()).collect();
            let vectors = model.passages(&texts)?;
            let mut s = self.lock();
            if s.generation != generation {
                break;
            }
            for ((key, _, ids), v) in chunk.iter().zip(vectors) {
                let vector: Vector = v.into();
                s.computed += 1;
                s.cache.insert(*key, vector.clone());
                s.rows.extend(ids.iter().map(|id| (*id, vector.clone())));
            }
        }
        Ok(())
    }

    pub(super) fn status(&self) -> Value {
        let s = self.lock();
        json!({"phase":s.phase.unwrap_or("idle"),"total":s.total,"ready":s.rows.len(),"reused":s.reused,"computed":s.computed,"elapsed_ms":s.elapsed_ms,"persisted":s.persisted})
    }

    pub(super) fn nearest<'a>(
        &self,
        docs: &[&'a StoredDocument],
        q: &[f32],
    ) -> Vec<(&'a StoredDocument, f32)> {
        let mut s = self.lock();
        if s.phase != Some("ready") {
            return Vec::new();
        }
        // Positions are valid only for this exact ordered scope. Graph
        // invalidation discards this cache even when all summaries survive.
        let mut hash = blake3::Hasher::new();
        for value in q {
            hash.update(&value.to_le_bytes());
        }
        for d in docs {
            hash.update(&d.node_id.to_le_bytes());
        }
        let key = hash.finalize();
        let resolve =
            |hits: &[(usize, f32)]| hits.iter().map(|&(i, score)| (docs[i], score)).collect();
        if let Some(hits) = s.nearest.get(&key) {
            return resolve(hits);
        }
        let mut scores: Vec<_> = docs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| Some((i, cosine(q, s.rows.get(&d.node_id)?))))
            .collect();
        let cmp = |a: &(usize, f32), b: &(usize, f32)| {
            b.1.total_cmp(&a.1)
                .then_with(|| docs[a.0].node_id.cmp(&docs[b.0].node_id))
        };
        if scores.len() > 10 {
            scores.select_nth_unstable_by(10, cmp);
            scores.truncate(10);
        }
        scores.sort_by(cmp);
        if s.nearest.len() >= 64 {
            s.nearest.clear();
        }
        let result = resolve(&scores);
        s.nearest.insert(key, scores);
        result
    }
}
