# Code Mode for CGRX

Code Mode is an optional local MCP server. It exposes three methods over stdio.
A trusted Node host connects to CGRX and any explicitly configured stdio
connectors. An isolated JavaScript program receives only the granted methods,
works on local data and returns a bounded result. The ordinary MCP server,
daemon protocol and client configuration remain unchanged.

## Start a separate client

Use Node 26 and a CGRX binary with `count-text`. From this checkout:

~~~sh
cargo build --locked --release -p cgrx-cli
cd scripts/code-mode
npm ci --ignore-scripts --no-audit --no-fund
npm test
~~~

Create a private JSON file outside the repository. Use absolute paths.
The following example connects to the [shared daemon](daemon.md).

~~~json
{
  "repo": "/work/app",
  "binary": "/opt/cgrx/bin/cgrx",
  "socket": "/home/me/.cgrx-run/graph.sock",
  "store": "/home/me/.local/state/cgrx-code-mode",
  "reads": ["status", "search_graph", "get_outline", "prepare_task_context"]
}
~~~

Set the client command to an absolute Node executable, with arguments
`/absolute/checkout/scripts/code-mode/server.mjs /absolute/config.json`.
Omit `socket` to launch a private full-profile CGRX stdio process.
With a socket, optional `connector` selects an absolute launcher for
`connect <socket>`. Keep `binary` pointed at CGRX for token counting.

For several worktrees replace `repo` with `"repos": ["/work/app", "/work/lib"]`
(1–32 canonical absolute paths). Supply one exact top-level `repo` on
every call, including search and describe. Never pass it inside JavaScript.
This keeps handles and saved workflows separate. Multi-root mode excludes
external connectors, effects, memory recall, validation and task execution.
For an unregistered checkout use ordinary MCP with its own root. Verify
registration with `search` using `{"repo":"/work/app","query":"status"}`.

Choose the profile before writing a workflow. Compact graph replies can
contain `cols`, `rows` and a path table instead of `matches`.

For type information run `node server.mjs /absolute/config.json --types`.
This connects to the configured servers and prints TypeScript declarations
for the allowed methods. Types are projected from the available JSON schemas.
For open response schemas inspect actual data. Types are guidance, not
runtime validation. Execute takes JavaScript, without TypeScript syntax.

## Discovery and execution

1. Call `search` with `{"query":"outline"}`. Use a narrower keyword when
   results are truncated.
2. Call `describe` with `{"method":"cgrx.get_outline"}` to see argument
   names, the signature and the upstream description.
3. Call `execute` with an async function body. Await every call and return a
   JSON value. Bind parameters through `input` rather than inserting them in
   program text. The host supplies the canonical root to CGRX.

~~~json
{
  "code": "const s = await api.cgrx.status({brief:true}); const o = await api.cgrx.get_outline({path:input.file}); return {freshness:s.freshness, symbols:o.n ?? o.symbols.length, gaps:o.gaps ?? o.coverage_gap_count};",
  "input": {"file":"src/main.ts"},
  "budget": 500,
  "saveAs": "outline-count"
}
~~~

Use `{"workflow":"outline-count","input":{"file":"src/cart.ts"}}` to repeat
the operation. The host stores successful program source only in an exclusive
owner-private file under a configuration-specific directory. Names use ASCII
letters, digits, underscores or hyphens, at most 48 characters. Existing names
cannot be replaced. Do not embed sensitive data. Repeated successful code can
return `suggestSave`. Only explicitly requested saves persist.

For intermediate data use `keep:true` and then `from` with the returned
handle instead of `input`. The last four retained or paged results live in
this client connection only. Handles represent historical values. Recheck
freshness after edits. When `truncated` is true on a page, concatenate its
`json` fragments in order using `{"handle":"…","offset":123}` with the exact
`next` value until null. Parse the combined JSON once. Do not re-execute a
side effect to fetch a page. An upstream partial flag survives local filtering.
Inspect coverage, errors and snapshots before trusting a negative result.

## Trust boundaries

- A separate Node process loads QuickJS in WebAssembly, with a new runtime
  for each program. No guest filesystem, network, shell, host environment,
  module loader or Node bindings are provided. Node permissions limit the
  worker to reading its own runtime files. The host and connectors are
  trusted processes with their own OS permissions.
- One active execution per server. Limits include 16 KiB program, 32 KiB
  input, 16 MiB guest heap, 512 KiB guest stack, 500 ms guest time excluding
  connector waits, 45 seconds wall time, 12 calls, 2 MiB aggregate connector
  results and 262144 serialized result characters. Calls queued together
  are dispatched in order. A failure stops the program. The default response
  budget is 800 o200k_base tokens, configurable from 256 to 4000. The output
  budget does not cover tool definitions, request text or model reasoning.
- Only trusted operators should edit configuration or saved programs. Do not
  grant access to data that a client may not see. CGRX metadata can refresh
  on reads. The host disallows repo overrides and disables implicit context
  memory, automatic training and execution flags on reads.
- For another MCP, set `external` to an object mapping a short connector name
  to `{"command":"/absolute/program","args":[],"reads":["lookup"]}`.
  Call `api.myConnector.lookup(...)` using the configured name. Only text or
  structured responses are supported. Verify every read grant. Even a remote
  lookup can disclose arguments or have hidden effects. Keep private data
  separate from external services. The sandbox cannot prevent information
  transfer through a capability you grant.
- No write methods are exposed by default. A trusted operator can list
  specific methods under `effects` instead of `reads`. CGRX supports explicit
  grants for memory mutations, `run_task` and `validate_change`. Verify
  the proposed code, target, arguments, digest and user authorization.
  Only then run `node server.mjs /absolute/config.json --approve DIGEST`
  outside the guest. The caller must rerun the same program and input. The
  approval is bound to the configuration, program, input, method and exact
  arguments. It is consumed before dispatch and permits one effect. An
  unused approval remains until consumed or removed by the operator.
  Never approve automatically. On interrupted calls, inspect the upstream
  state before deciding how to proceed. No rollback or automatic retry.
- Do not use a partial or failed result to claim a check passed. A returned
  result is computed by the supplied program, not independently verified.

## Local comparison

From `scripts/code-mode` run `node benchmark.mjs /absolute/suite`. The suite
directory contains one JSON config per project and a `bench.json` array
of tuples `[configStem, relativePath, exactSymbol, optionalReactComponent]`.
Use a compact daemon allowing batch, status, search_graph and get_outline.
Grant the three reads in the bridge. The optional fourth value requires
a trusted `ui` connector with `ui_find_source` for the same worktree.
Use a dedicated store for benchmark workflows. The harness rotates the
order of direct, batch, inline and saved calls and verifies equivalent
fields against the current source. It writes `mode-results.json` locally.
Run on a stable checkout. Results include setup costs separately.
