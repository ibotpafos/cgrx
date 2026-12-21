# Share warm graphs across local MCP clients

On macOS and Linux, run one foreground CGRX owner per trusted user and
configuration. Use a short absolute socket path in a dedicated local directory
owned by the current user, mode 0700. No TCP listener or Codex config is needed.

~~~sh
mkdir -m 700 "$HOME/.cgrx-run"
cgrx daemon "$HOME/.cgrx-run/graph.sock" --toolset full --response-profile token-efficient
~~~

Wait for `ready`. In another terminal or as an MCP client's stdio command, use

~~~sh
cgrx connect "$HOME/.cgrx-run/graph.sock"
~~~

The connector forwards newline-delimited MCP requests. Configure
[UI source lookup](ui-observation.md) with the same socket after its repository
argument. Plain `serve`, standalone CLI operations and UI sessions without
a socket keep their independent behavior. No connector starts or replaces a
daemon. Supervise the foreground process if restart is needed. Stop it with
Ctrl-C or SIGTERM. A new owner can reclaim a stale socket after acquiring
the directory lock. Ordinary files and active sockets are refused.

## Operation

- The owner opens a graph on first use and retains up to two canonical
  worktrees for one hour of inactivity with a 2048 MiB soft retention budget.
  Tune `--max-repos`, `--idle-seconds` and `--memory-budget-mib` on the owner.
  Index updates, normal freshness checks and pressure eviction still apply.
  After eviction the next call pays cold loading cost again.
- Up to 16 connections can stay open. Each can have one request in progress.
  The owner serializes graph access. A slow operation can delay other clients.
  Disconnecting does not cancel an already submitted operation.
- Pass absolute worktree roots on project calls. Verify `status.server.pid`
  is the owner's PID across clients. Check refreshed definitions after edits.
  When usage logging is enabled, router hits indicate graph reuse, not reuse
  of old query results.
- Continuation handles and delta history stay local to each connection.
  After disconnect, reconnect explicitly and rediscover handles. Check durable
  state after an uncertain write. The connector does not replay requests.

## Trust and optional tools

Anyone with socket access has the owner's tool permissions. Only connect
trusted clients. Use separate private directories for separate trust scopes.
Toolset, models, validation permissions and usage logging belong to the owner.
Use the least privileged toolset that serves your clients. Client allowlists
are not server authorization. No network or third-party access is required
for the socket transport.

For optional local bundles, start the full owner with `CGRX_BUNDLE_PYTHON`
set to an absolute trusted Python 3.11+ interpreter. Set `CGRX_BUNDLE_READS`
to a comma-separated allowlist of reads such as
`status,search_graph,prepare_task_context,get_outline`. Use `batch` for one
to eight same-worktree reads, `search_bundle` for discovery, and the workspace,
context and summary tools for compact results. Check individual failures.
The helper is embedded. The scripts do not need to be on the client's PATH.

Run the transport tests with

~~~sh
CGRX_TEST_BINARY="$PWD/target/release/cgrx" python3 scripts/test_daemon.py
~~~

The optional UI tests also exercise a token-efficient daemon.
