//! Executable CGRX runtime shared by the CLI and real-execution benchmark.

mod cargo_roots;
pub mod file_watcher;
pub mod github_examples;

pub use file_watcher::{FileWatcher, FileWatcherEvent, NotifyWatcher};
mod intent;
mod runtime;

pub use runtime::security::SecurityAuditConfig;
pub use runtime::{
    GraphDirection, GraphPublication, GraphSnapshot, GraphViewRequest, ImportRuntimeEvidenceReport,
    IndexReport, MemorySnapshotReader, OrientPreparation, OrientReport, RiskBaseline, Runtime,
    RuntimeConfig, RuntimeError, RuntimeEvidenceFormat, RuntimeInsight, RuntimeInsightsReport,
    SemanticRerankReport, TestCaseResult, TestOutcome, TestRunRecord,
};

/// Git executable used by all runtime subprocesses.
///
/// An explicit override is a single executable path, never shell arguments.
/// Invalid overrides fail normally; unset preserves PATH lookup.
pub fn git_executable() -> std::ffi::OsString {
    std::env::var_os("CGRX_GIT").unwrap_or_else(|| "git".into())
}

pub use runtime::quality::QualityWorker;
