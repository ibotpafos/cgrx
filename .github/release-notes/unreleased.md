# Unreleased

- Both MCP serving modes now default to `standard`. Add `--toolset full` to retain access to extended tools, then restart the connection.
- For dead-code triage, use `list_quality_candidates` with `kind: "dead_code"`. This replaces `detect_dead_code`.
- The project map uses the 2D renderer with an SVG fallback. The 3D view and its assets have been removed.
- Run Fast Anything directly for performance profiling. CGRX no longer schedules profiler runs through the MCP server.
- `orient` uses built-in retrieval and snapshot-bound preparation caching. The experimental Laya sidecar has been removed.
- Use `get_code_snippet`, `trace_path` and `find_usages` for symbol evidence. Use MCP `expand` within the session that issued the handle.
- Search for public implementations directly with GitHub code search or a GitHub MCP connection. CGRX removes its experimental `find_examples` tool, `examples` command and bridge.
- The visualizer serves one application bundle and two worker bundles, including runtime evidence presentation.
- The Architecture view and `get_architecture` report packages, proven relationships, cycles, hotspots, communities and coverage. Hypothetical architecture strategies and their gate handoff field have been removed.
- The visualizer shows candidate pairs under **Similar functions**. Refactor Preview and Compare have been removed. For repository history, use `git log --graph --oneline` and `git show`.
- `suggest_refactors` returns `status: "review_required"`. In the full response, read `id` in place of `projection.id` and `incoming_calls` in place of `projection.preserve`. The compact response uses `candidate_id`. The strategy and predicted graph fields have been removed. Existing duplicate finding IDs and review history still apply.
