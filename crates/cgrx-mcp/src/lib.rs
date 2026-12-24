//! Synchronous, offline MCP surface for CGRX.
#![recursion_limit = "256"]

mod presets;
mod protocol;
mod sarif;
mod tools;

pub use presets::{
    McpMode, ResponseProfile, Toolset, resolve_mcp_mode, resolve_read_only,
    resolve_response_profile, resolve_toolset,
};
pub use protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse};
pub use sarif::{
    LineResolver, SarifResult, gate_to_sarif, severity_level, to_sarif, verdict_level,
};
pub use tools::{
    BackendError, SHARED_MEMORY_REPO, Server, ToolBackend, bound_task_context,
    model_visible_schema_json, revision_bound_handle, validate_memory_arguments,
};
