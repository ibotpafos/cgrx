# Share warm graphs across local MCP clients

On macOS and Linux, run one foreground CGRX owner per trusted user and
configuration. Use a short absolute socket path in a dedicated local directory
owned by the current user, mode 0700. No TCP listener or Codex config is needed.

~~~sh
mkdir -m 700 "$HOME/.cgrx-run"
cgrx daemon "$HOME/.cgrx-run/graph.sock" --toolset full
~~~

Wait for `ready`. In another terminal or as an MCP client's stdio command, use

~~~sh
cgrx connect "$HOME/.cgrx-run/graph.sock"
~~~

The daemon defaults to [Native Code Mode](code-mode.md): each `cgrx connect` client
receives its own isolated stateful JavaScript REPL session on its connection thread,
reclaiming memory automatically on disconnect. Pass `--mode classic --response-profile token-efficient`
to serve the legacy individual MCP tool surface instead.

The connector forwards newline-delimited MCP requests. Configure
[UI source lookup](ui-observation.md) with the same socket after its repository
argument. Plain `serve`, standalone CLI operations and UI sessions without
a socket keep their independent behavior. No connector starts or replaces a
daemon. Supervise the foreground process if restart is needed. Stop it with
Ctrl-C or SIGTERM. A new owner can reclaim a stale socket after acquiring
the directory lock. Ordinary files and active sockets are refused.

## Preload and watch selected projects

Pass `--registry /absolute/projects.json` to the daemon. The file is a JSON
array (regular file up to 1 MiB) of absolute local Git worktree roots, for example
`["/Users/me/code/api", "/Users/me/code/web"]`. Use a trusted file outside
the watched trees. Edit it and restart the owner to change the selection.
Canonical duplicates count once. Invalid roots and more distinct projects
than `--max-repos` prevent startup. The list selects background work only.
It does not restrict which worktrees a trusted client may request.

~~~sh
cgrx daemon "$HOME/.cgrx-run/graph.sock" --registry "$HOME/projects.json" --memory-budget-mib 3072 --toolset full
~~~

`ready` means the transport accepts connections. Initial graph construction
is queued separately. Inspect the registry without forcing a graph refresh:

~~~sh
cgrx doctor "$HOME/.cgrx-run/graph.sock" --json
~~~

The daemon reports the last background snapshot, elapsed milliseconds, queued
work, event counts, completed refreshes, failures, deferrals and watcher errors.
The same data is available over JSON-RPC through `cgrx/core`. Each registered
graph runs in a separate worker. `resident_bytes` measures that worker's
physical footprint on macOS or RSS plus swap on Linux. An absent measurement
is null. `footprint_bytes` includes the parent and tracked workers.
`memory_store_bytes` is the file size on disk. Check `last_eviction` and
`recommendation` before adjusting the soft budget.
Check `resident` and `completed` together. An evicted project keeps historical
counters. The registry asks all owners concurrently with one 150 ms deadline.
A partial report sets `partial: true` and lists missing owners under `busy`.
Each entry gives the registered root (null for the default queue) and a
`queue` value of `full` or `waiting`. Counts cover responding owners only.
Retry before inferring eviction or restarting a worker. The report is
not atomic across projects. In a compact profile, the revision tag alone cannot prove freshness.
Verify changes through normal lookups. A resident graph is reported active
for the first minute after loading or client activity, then warm until eviction.

Native filesystem notifications schedule work after 200 ms of quiet time.
Continuous bursts have a two-second coalescing window. Runtime caches and
common dependency and build directories are ignored. Events are hints. The
owner uses the normal incremental refresh path, including its full rebuild
fallback, and still checks live inputs on each foreground lookup. After a
watcher error check the project directly and restart if events stop arriving.

Foreground requests take priority over queued jobs. One background refresh
at a time runs across all registered worktrees. Each worktree waits between updates according to the last
job duration. Busy resource slots cause deferral. Failures use bounded
retries. A refresh already running cannot be preempted. Idle and capacity
evictions wait for a client. After a memory eviction the daemon can restore
a graph after ten seconds, before the idle deadline, when its previous
footprint fits within 80% of the shared budget alongside current allocations.
The scheduler does not run tests, change source or call models
on its own. Existing runtime indexing policies still apply.

### Adaptive scheduling

On macOS a verified Logic toolbar sample with play or record active
defers new registry refreshes across this daemon for three seconds.
Further observed activity renews the interval. A stopped sample clears
it. The scheduler checks pending work every 500 ms while deferred and
reports pressure `audio`. It never starts monitoring Logic by itself.
Running and foreground operations continue.

The daemon routes exact working recalls (`task_id`, `memory_kind=working`,
`include_code=false`, no query, id or history) and working writes without
code references through a separate queue. These responses pin Git HEAD
with generation zero and an all-zero digest. They provide no graph evidence.
Request status separately when graph freshness matters. Working records
receive embeddings on demand during semantic search. A retry of the same
record at the same revision uses its canonical identity. After an uncertain
write, recall the task and check its version before taking further action.

The registry report shows the most recently sampled `load_per_cpu`, the
selected `pressure` level and a cumulative `throttled` count. Load is the
one-minute OS load average divided by available logical CPUs, not CPU usage
in percent. At a ratio of one or more the minimum delay from the start of
a burst increases to 450 ms. At 90% of the process budget, under a macOS
memory warning or with less than 10% available Linux memory, it increases
to 1200 ms. Memory takes precedence. Unavailable signals are ignored.
Foreground freshness checks still run during the delay.

For registry owners the optional similarity index is rebuilt on demand after
edits. Similarity and unrestricted refactor queries trigger the build and
can scan directly until the new index is ready. A previously built index
is used only for the matching snapshot. Ordinary graph refreshes, the
standalone server and explicit quality checks retain their normal guarantees.

## Operation

- The owner opens a graph on first use and retains up to two canonical
  worktrees for one hour of inactivity with a 2048 MiB soft retention budget.
  Tune `--max-repos`, `--idle-seconds` and `--memory-budget-mib` on the owner.
  Index updates, normal freshness checks and pressure eviction still apply.
  After eviction the next call pays cold loading cost again.
- Up to 16 connections can stay open. Each can have one request in progress.
  Use separate connections for parallel work. Each registered worktree has
  a graph queue and a separate working checkpoint queue. A slow operation can
  delay requests for that worktree. Other projects can proceed subject
  to shared admission and memory limits. Protocol discovery is independent.
  Unregistered paths use the first queue, which also owns any extra cache
  slots. Capacity eviction prefers unregistered graphs. With no spare slots,
  an unregistered path can evict the graph in
  that queue. Status retention counters refer to the serving queue.
  Brief status waits up to 150 ms for an owner to accept the request. A full
  queue or expired wait returns `cgrx.resource_busy` with `request_started=false`
  and `queue`. Retry after indexing. An accepted status can still take time
  to open or refresh the graph. Disconnecting does not cancel a started operation.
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
CGRX_MCP_MODE=classic CGRX_TEST_BINARY="$PWD/target/release/cgrx" python3 scripts/test_daemon.py
~~~

The optional UI tests also exercise a token-efficient daemon.
