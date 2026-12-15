# Tool presets

Presets restrict both the advertised MCP tools and calls accepted by the server.
They do not change enabled tools' behavior or guarantee a read-only process:
managed calls may refresh persistent indexes and session state.

## Presets

| Preset | Count | Tools |
| --- | ---: | --- |
| `minimal` | 10 | `status`, `memory_recall`, `search_graph`, `get_outline`, `trace_path`, `find_usages`, `get_code_snippet`, `check_index_coverage`, `check_framework_gates`, `check_security_gates` |
| `standard` | 27 (+ Papr) | `minimal` + `orient`, `prepare_task_context`, `prepare_change_plan`, `prepare_edit_bundle`, `diagnose_failure`, `prepare_fix`, `review_change`, `generate_test_plan`, `find_implementation_examples`, `analyze_change_impact`, `validate_change`, `papr_search_calls`, `expand`, `get_architecture`, `memory_record`, `memory_record_batch`, `memory_update`, `memory_forget` |
| `full` | 36 (+ Papr) | `standard` + `scan_risks`, `check_change_gates`, `check_repository_gates`, `ingest_runtime_evidence`, `suggest_refactors`, `list_quality_candidates`, `get_candidate_details`, `get_quality_index_status`, `update_quality_candidate_status` |

Both serving modes default to **standard**. To keep using tools from the
previous multi-repository default, add `--toolset full` to the server arguments
and restart the MCP connection. Use `list_quality_candidates` with
`kind: "dead_code"` for dead-code triage.

Both presets expose [validate_change](../README.md#validate-a-change).
Execution requires a trusted configuration for that exact worktree and
an explicit `run: true` request.

To add `papr_search_calls` to `standard` or `full`, configure `CGRX_PAPR_SOCKET` and
restart the connection. See [Papr provider setup](papr.md).

## Migrate retired commands

- Replace `explain_symbol` with `get_code_snippet` for the definition,
  `trace_path` for caller or callee paths, and `find_usages` for references.
  Copy the selected definition's `symbol_ref` from search or outline.
- To continue an `orient` result, send `expand` through the same MCP session
  using its returned handle.
- For `find_examples` or `cgrx examples`, use [GitHub search](github-examples.md).

## Selection

Both serving modes use the same resolution:

1. A nonempty, trimmed `CGRX_TOOLSET` environment value wins over the flag.
2. Otherwise, `--toolset minimal|standard|full` selects the preset.
3. Without either, `standard` applies.

Values are trimmed and case-insensitive. An invalid selected value warns on
stderr and falls back to **standard**, even in multi-repo mode; an invalid
nonempty environment value does not fall through to the flag. Empty or
whitespace-only environment values are ignored. A missing multi-repo flag value
is a CLI error.

```bash
# Single-repository default: standard
cgrx serve --root /absolute/project

# Multi-repository default: standard
cgrx serve --multi-repo

# Enable extended tools in multi-repo mode
cgrx serve --multi-repo --toolset full

# Explicit minimal, with each tool call routed by its repo argument
cgrx serve --multi-repo --toolset minimal

# Environment wins over --toolset full
CGRX_TOOLSET=standard cgrx serve --multi-repo --toolset full
```

## Wire behavior

The `initialize` result's `instructions` reports
`Toolset: <name>; response profile: <profile>.`
`tools/list` advertises only enabled tools. Disabled and unknown tool calls
return JSON-RPC `-32602` with `error.data.code = "cgrx.tool_not_found"`.

Multi-repo tool schemas require an absolute Git worktree-root `repo` argument
on every call. Disabled calls are rejected before memory validation, resource
admission, repository loading or tool execution. Enabled calls keep the existing
routing, repository isolation and handle lifetime rules. Usage logs retain known
public tool names (including disabled tools), redact unknown names to `unknown`,
and never record arguments, source, raw queries or handles.

## Response profiles

Both serving modes default to `token-efficient`. Successful repository tool
calls return compact model-visible JSON text in `content` **and** an object in
`structuredContent`, as required by the advertised `outputSchema`.
In `token-efficient`, that object is the same compact projection, not an omitted
channel. In `full`, it is the complete internal report; `content` stays compact.
Use `structured-only` with clients that read `structuredContent` directly.
It returns the compact object there and an empty `content` array. Multi-repo
responses preserve repository and handle decoration.

```bash
CGRX_RESPONSE_PROFILE=full cgrx serve --multi-repo
cgrx serve --multi-repo --response-profile full
```

A nonempty `CGRX_RESPONSE_PROFILE` wins over `--response-profile`.
Values are trimmed and case-insensitive: `full`, `token-efficient`,
`token_efficient`, `compact` and `structured-only` are accepted. Invalid selected values warn and
fall back to `token-efficient`.
