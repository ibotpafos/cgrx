use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use cgrx_core::{RepoSnapshot, ResolverClass};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::{Runtime, RuntimeError, StoredArc, StoredDocument, StoredDocumentWire, StoredIndex};

thread_local! {
    static PROJECT_ONLY: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn decode(bytes: &[u8]) -> serde_json::Result<StoredIndex> {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PROJECT_ONLY.set(self.0);
        }
    }
    let _restore = Restore(PROJECT_ONLY.replace(true));
    serde_json::from_slice(bytes)
}

pub(super) fn documents<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<StoredDocument>, D::Error> {
    if !PROJECT_ONLY.get() {
        return Vec::deserialize(d);
    }
    // Validate wire records so corruption cannot become a successful recall.
    visit(d, |_: StoredDocumentWire| {})?;
    Ok(Vec::new())
}

pub(super) fn arcs<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<StoredArc>, D::Error> {
    if !PROJECT_ONLY.get() {
        return Vec::deserialize(d);
    }
    // Keep just the witness needed by the common SCIP compatibility validation.
    let mut scip = None;
    visit(d, |arc: StoredArc| {
        if scip.is_none()
            && arc
                .evidence
                .as_ref()
                .is_some_and(|e| e.resolver == ResolverClass::ScipConfirmed)
        {
            scip = Some(arc);
        }
    })?;
    Ok(scip.into_iter().collect())
}

fn visit<'de, D, T, F>(d: D, inspect: F) -> Result<(), D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
    F: FnMut(T),
{
    struct Elements<T, F>(F, PhantomData<T>);
    impl<'de, T: Deserialize<'de>, F: FnMut(T)> Visitor<'de> for Elements<T, F> {
        type Value = ();
        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("a sequence")
        }
        fn visit_seq<A: SeqAccess<'de>>(mut self, mut sequence: A) -> Result<(), A::Error> {
            while let Some(value) = sequence.next_element()? {
                (self.0)(value);
            }
            Ok(())
        }
    }
    d.deserialize_seq(Elements(inspect, PhantomData))
}

/// Verified generation and live worktree inputs without queryable graph tables.
pub struct MemorySnapshotReader(Runtime);

impl MemorySnapshotReader {
    /// Generation zero pins a revision only, including a verified unborn HEAD.
    pub fn checkpoint(root: &Path) -> Result<RepoSnapshot, RuntimeError> {
        Ok(RepoSnapshot {
            repo_revision: super::git_helpers::managed_base_revision(root)?,
            working_tree_digest: cgrx_core::Hash32([0; 32]),
            graph_generation: 0,
        })
    }

    pub fn open(state: &Path) -> Result<Self, RuntimeError> {
        let mut stored = Runtime::read_verified_index(state, true)?;
        stored.arcs.clear();
        stored.similarity_index = Default::default();
        Ok(Self(Runtime::from_verified_index(state, stored)))
    }

    pub fn refresh(&mut self, root: &Path) -> Result<RepoSnapshot, RuntimeError> {
        self.0.refresh_inner(root, false)?;
        self.0.stored.documents.clear();
        Ok(self.0.snapshot().clone())
    }
}
