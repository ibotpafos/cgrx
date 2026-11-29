# Papr candidate search

Since `v0.1.0-alpha.22`, the global `cgrx` MCP can expose `papr_search_calls`.
A separate project MCP named `cgrx_papr` is not needed. Papr is opt-in:
global MCP registration does not mean every worktree has an index. Use it
only when the live server advertises the tool and a matching Papr index is
known to be available. Otherwise use ordinary graph and source lookup.

After `status`, pass the canonical `repo` and an intent `query` (up to 768
UTF-8 bytes). The trusted local Papr Code 0.6B provider receives the worktree,
revision, graph generation, and query over a Unix socket. Do not send
credentials, private logs, or unrelated file contents as queries.

CGRX checks up to eight unique caller definitions from up to five candidate
ranges and returns their direct static callees under `checked`. Read
`skipped`, `total`, and `truncated`. Candidate ranges alone are not evidence;
an empty result does not prove a call is absent. Check source and index coverage.
Papr does not change `orient`, rerank standard retrieval, or write graph edges.

- `cgrx.papr_unavailable`: fall back to ordinary CGRX.
- `cgrx.papr_index_stale`, `cgrx.papr_stale`, or `cgrx.papr_graph_stale`:
  check `status` on the same worktree. Retry only after the index and graph
  match; do not reuse old candidates.
- `cgrx.papr_provider`: no valid provider reply. CGRX already retries a socket
  read timeout once on a fresh connection (3 s per read timeout) and logs
  `PAPR_TIMEOUT` on stderr. Invalid or stale replies do not trigger that retry.
  Fall back to ordinary graph and source lookup instead of looping.

CGRX does not install or start a provider. For an explicitly requested setup,
point `CGRX_PAPR_SOCKET` at the local provider and allow `papr_search_calls`
if the client uses a tool allowlist. For frozen `serve --state`, set
`CGRX_PAPR_ROOT` to the matching worktree and reopen a matching graph after
changes.
