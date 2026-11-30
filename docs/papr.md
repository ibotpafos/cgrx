# Papr candidate search

`papr_search_calls` is an opt-in MCP tool in the `standard` and `full` toolsets.
A local Papr Code 0.6B provider returns up to five byte ranges. CGRX checks up to
eight unique definitions in candidate order and returns only direct,
static native graph calls. Candidate ranges alone are not evidence, and
missing calls are inconclusive. Papr does not change `orient` or the graph.

Set `CGRX_PAPR_SOCKET` to your private Unix socket before starting CGRX.
Managed sessions bind to the routed worktree. For a frozen `serve --state`
session, set `CGRX_PAPR_ROOT` to the associated local worktree explicitly.
No model or provider is started by CGRX and no network access is needed.
Restart the server after setting the socket. CGRX advertises the tool when
`CGRX_PAPR_SOCKET` is set to a nonempty value. If the configured provider
cannot be reached, the call returns `cgrx.papr_unavailable`.

Protocol: one newline-terminated JSON request
`{schema, model, repo, revision, generation, query}` on the socket. The
provider returns `{schema, model, repo, revision, generation, candidates}`
and closes the connection. The schema is `cgrx.papr-candidates.v1`, model
`papr-embed-code-1-0.6b`; each candidate has a repository-relative `path`
and a half-open byte range `start_byte`/`end_byte`. Providers should only
serve indices bound to the supplied repository revision and graph generation.
CGRX rejects mismatched replies and does not trace through source ranges
whose file bytes differ from the graph. The input is capped at 768 UTF-8 bytes,
the reply at 16 KiB, and the socket read/write timeout is 3 seconds.
If reading the reply times out, CGRX logs the socket error kind and errno
on stderr and retries once on a fresh connection. Invalid replies and
provider-reported stale indexes are not retried by this transport rule.

A provider can return the same envelope with `candidates: []` and
`error: "papr_index_stale"` while updating an index. CGRX reports
`cgrx.papr_index_stale` without using old candidates. An updated provider
can include up to 64 `changed_paths` (including paths reverted to the
seed state). CGRX checks them against its graph; a managed session
refreshes that worktree once if needed. A frozen session must reopen a
matching graph instead of serving stale calls.

