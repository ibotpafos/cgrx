# CGRX feedback follow-up

Keep the existing multi-repository router, scoped graph and memory store.
Use local metadata only. Exercise each change with the existing Cargo fixtures.

1. In `tests/multi_repo.rs`, stop the fixture graph worker. Verify one status
   retry returns the original snapshot. Keep mutations outside the retry path.
2. Extend `multi_repo.rs` and the CLI usage report. Test legacy rows and new
   admission, empty, partial and analysis cache fields with privacy checks.
3. Use a function-value reference in the runtime fixture. Keep lexical hints
   separate from callers and drop them before verified evidence under budget.
4. In `agent_memory.rs`, check complete query coverage against repeated terms
   after visibility filtering. Preserve identity and durable-write checks.
5. Check tool routing in the installed skill, read-only CLI fallback and weekly
   summaries separately. Run workspace tests, formatting and Clippy before handoff.
