# Native Code Mode for CGRX

For native applications use the [local Freefall window API](ui-observation.md#local-window-api).
It shares the existing computer opt-in, worker and access checks. Start with a
specific parameter and keep repeated observations on the same connection.

## Engineering workflows

See [Project commands](project-commands.md) for the CLI and [semantic edits](semantic-engine.md) for TypeScript. Use the same `cgrx.workflow` handle for consecutive delta requests.

| Name | Behavior |
|---|---|
| `prepare` | Accepts the same options as context and enables graph intelligence. Classifies task wording heuristically. With `delta:true`, merge only `context.unchangedSections` from the last successful response to the same query. Refresh without delta after a lost response. |
| `diagnose` | Pass a sanitized `log`. The top eight exact recurring error lines are counts, not proven root causes. The original diagnosis accompanies them. |
| `triage` | Prioritizes retained calls and contract changes, deduplicates identical evidence, returns up to 32 items. Only explicitly verified findings can be marked verified. |
| `verify` | Pairs review and test plan at a common base. Previews 1–8 path/symbol targets by default. `run:true` invokes configured verification checks. Gaps or inconsistent snapshots require further inspection. A full-suite recommendation never starts an extra command. |
| `memory-audit` | Lists possible duplicate record IDs and stale references on one recall page without returning facts or deleting anything. Narrow by query/path if partial. |

## Worktree tasks

```js
const job = cgrx.at(input).task.prepare({
  intent: "fix intermittent playback errors", base: "HEAD", maxTokens: 12000
});
await job.analyze();
await job.plan();
await job.test();
const preview = await job.verify();
return {status:preview.status, summary:job.summary()};
```

Keep the handle in one session. Steps can be repeated after errors.
`edit(edits)` previews a bundle and `review()` groups findings. Neither edits files.
`test()` plans checks. The task methods `review()` and `verify()` follow up to
18 pages of 50 changes, checking revision, snapshot and totals between pages.
Use a fresh execute turn for a large review. The underlying 24-call turn
budget still applies. `coverage.complete` describes pagination only. It does
not certify semantic coverage or test execution. See [review coverage](review-coverage.md).
Unresolved gaps remain partial. If the page limit is reached, continue with
`review_change({base,limit:50,cursor:result.next_cursor})`.
Both `job.verify` and the verification stage of `job.run` require
`{run:true,confirm:true}` to execute configured targets.
Add `remember:true` to record a successful verification as episodic memory.
Check the returned memory status before retrying. Memory audit reports
possible conflicts for simple key=value facts without automatically merging them.

### Task execution and recovery

```js
const job = cgrx.at(input.repo).task.prepare({intent:input.intent,paths:input.paths});
const progress = await job.run({stages:["analyze","plan","test","review","verify"]});
return progress;
```

Stages run in the displayed order. A subset is allowed. The test stage
plans tests. The default verification is a preview. Failed stages stop the
sequence. A partial result persists in the summary even if a later stage
returns successfully. For large changes, review walks the pages and verify
checks the first page again, falling back to broader checks on gaps.

Use `await job.save({key:"case",confirm:true})` for an explicit working-memory
checkpoint. Confirm `verified` before leaving. Restore into a fresh matching
task with `await job.restore({key:"case"})`. The checkpoint contains the last
32 step summaries and remaining budget. Its digest binds the task, worktree,
base revision and indexed snapshot. Files outside the index need independent
checks. A missing or stale checkpoint leaves the job untouched. Restore never
replays writes, restores permissions, or certifies previous checks. Resume by
supplying the desired stages. Packets, receipts and pending edits stay session-local.

To apply a previously inspected native preview in the same REPL, supply
`input.edit_authorization = {action:"apply-and-rollback",id}` on the host
request and call `job.run({editId:input.edit_authorization.id,run:true,confirm:true})`.
The ID must belong to this worktree. The job applies the preview before the
first test, review or verify stage. Verification must be last. If verification
fails, remains incomplete, or throws, the job attempts rollback of this edit
only. Check `edit.state`. A changed file blocks rollback. A killed process or
turn timeout may interrupt cleanup. Inspect the worktree before retrying.
Configure checks before use. Only the supplied edit is covered by rollback,
never other files produced by test runners.

`await job.learn({path:"src/model.ts",fact:"Check model imports",helpful:true,confirm:true})`
records a code-linked lesson after explicit feedback. The same file and trimmed
fact share a record. Repeated feedback is idempotent and changed feedback uses
the current version. Incorrect lessons stay available for audit at confidence
100 but are excluded from automatic task context. A changed file invalidates its
previous lessons. Keep confidential data and raw logs out of facts.

`pause()` blocks new steps until `resume()`. An active step can finish.
`maxTokens` is a soft budget for step results. An oversized final result may
exceed it. Unmeasurable results exhaust the remaining budget.
Use `job.usage({model,input,output,usdPerMillion:[inputRate,outputRate]})`
once per provider usage report. Missing rates make that model's cost unknown.
These user-supplied counts are separate from step estimates.

`cgrx.workflow.pack(json)` uses a dictionary when it saves tokens.
`job.pack(json)` instead keeps up to 512 strings across calls. Append each
`add` array to your dictionary at the given `offset`, then resolve objects
like `{"$ref":0}` by index. The first packet can be larger. Use `{reset:true}`
as the second argument if a packet was lost. Both forms reserve the key
`$ref` and accept up to 262144 serialized characters.

### Diagnosing incomplete results

Use `const result = await job.review()` with `optimize:false` to inspect
`result.diagnostics`. Each observed cause has a code, count and recommended
action. Unknown omission counts are null. A complete inventory can still
have unresolved calls. In raw `review_change`, inspect `file_evidence[].structure`
for file formats outside the symbol graph.

On a failed check, inspect `result.diagnosis` from `job.run()` and its
bounded list of affected targets. After an applied edit, check
`result.recovery.status`. If rollback is unconfirmed, inspect the worktree
before retrying. Exceptions still reject the promise. Extensible errors
carry the stage and recovery details when available.

### Explicit dependencies across repositories

```js
const [consumer, provider] = input;
return await cgrx.crossRepoGraph({
  repos: [consumer, provider],
  modules: [{repo:provider, language:"typescript", specifier:"@org/types"}],
  limit: 20
});
```

Use 2–8 distinct absolute repository roots and up to 32 exact TypeScript
or Python module names. Omit modules for automatic TypeScript package.json name discovery in the supplied roots. Use explicit mappings for Python and ambiguous packages. An
`IMPORTS` edge cites the consumer's import span. It does not establish
which function ran. Inspect gaps before relying on an empty result.

Use `await cgrx.dataFlow({symbol:"root",path:"src/main.ts",depth:2})`
to follow value origins through named TypeScript functions across 1–3 call
levels. It handles async declarations, awaited calls, const aliases, supported
`if`/`else` branches, and `while` loops with immutable tracked bindings.
Edges inside branches or loops describe flow at the indexed site if execution
reaches it. A call result carries an origin only when all analyzed return paths
agree.

Argument transfers require an exact indexed call site in the same snapshot and
a supported positional signature. A callee with unsupported body syntax can
still receive proven arguments. Check `unknown` for gaps from unsupported
statements, mutation, dynamic calls, or divergent returns.

## Token Optimizer 4.0

Reuse the same `const b=cgrx.at(input)` and pass a shared `contextKey`
to related `b.task.prepare` calls. The proxy retains up to eight keys.
Resolve a repeated packet with `job.read(packet.peer)`. Nested delta edits
use a path and replacement value, or just a path for deletion.
When evidence and budget permit, analysis can include one snapshot-checked
`context.predictedNext`. Inspect `run().review` for compact causes and
omissions. Use `job.review()` for detailed diagnostics.

Keep the same bound task across turns. Use the token-efficient MCP profile.

```js
const job = cgrx.at(input).task.prepare({
  intent: "trace audio calls", maxTokens: 6000
});
const page = await job.call("search", {query:"audio", limit:12});
return page;
```

`call` accepts read-only catalog methods and their aliases. It always runs
the tool, so edits or changed snapshots can invalidate prior results. New
tasks compact call, analyze, plan, test, edit preview, review and verify by
default. Pass `optimize:false` to prepare for the original schema. Direct
methods outside the task keep their response shapes.
For locally transformed results use `job.emit(value,"label")` explicitly.
Pass plain JSON. Keep raw values locally when later code needs the full schema.

For rectangular tables, `rowsFrom` may replace `rows` when smaller.
Each pair in `rowsFrom.columns` maps a column index to a string dictionary.
Cells in that column of `rowsFrom.rows` index the dictionary. Use
`job.read(packet.id)` to retrieve the original locally. The optimizer
summary separates incremental `columnSaved` from total savings and counts
`budgetDeferrals` and `budgetOverrun`.

- A short symbol reference such as `@1.3` means row 3 in result 1. Use
  `const row=job.resolve("@1.3")` then pass `row.symbol`, `row.path` and
  `row.symbol_ref` to usages. Links are local to the originating task.
- [Smart Context](smart-context.md) also uses `@1.d0` for definitions and
  `@2.c0` for plan candidates. Resolve `sourceFrom` to retrieve a repeated
  excerpt. For a deferred excerpt resolve the row's own short reference.
- A partial verification can group targets by file and replace repeated
  findings, gaps and file checks with counts and one example per category.
  `testGapsFrom:"gaps"` means both lists matched exactly. Inspect all details
  with `job.read(result.id)` before deciding on a fix. Use `optimize:false`
  for callers that require the complete arrays.
- `job.read(id)` restores the full JSON for a compressed packet. For
  `{same: n}` use `job.read(n)`. Deltas include `base`, new row `length`,
  indexed `changes`, remaining metadata in `rest` and pagination fields.
  The base columns are unchanged. Table packets use `$table` indexes into
  `tables` pairs of columns and rows. Dictionary packets use `$ref` indexes.
  The encoder compares candidate sizes with o200k_base. A successful status
  may be returned with just an ID and metadata. Errors and warnings are
  preserved. Always check pagination and coverage fields.
- For an authorized worker on the same worktree, pass the recipient's
  `job.known()` as the worker's `prepare({intent,known,optimize:true})`
  option. The manifest contains the repository path and SHA-256 fingerprints.
  The recipient resolves `{peer: hash}` via `job.read(hash)`. No implicit
  sharing or disk storage. Refresh the manifest after eviction. A task keeps
  up to 128 results and 524288 serialized characters, oldest evicted first.
  If a reference expires, fetch again without the old manifest.
- `job.summary().optimizer` counts raw and emitted payload tokens, savings,
  links, duplicates, repeated outputs with the same label, peer hits and
  unmeasured results. These figures exclude MCP envelopes, later reads,
  manifests and provider prompts. A repeated output can be a valid check.
  Oversized results bypass compression. A small remaining budget can yield
  `{overBudget:true,id}` for deferred inspection. This remains a soft limit.
- `job.usage({model,input,output,cached,eventId,usdPerMillion:[inRate,outRate,cachedRate]})`
  records provider usage. Input includes cached tokens. Repeated identical
  event IDs are ignored, conflicting reports rejected. Omit cachedRate if
  no input was cached. Missing applicable rates make `totalUsd` unknown.
  No prices are built in. Usage reports do not consume the payload budget.

## Logic Pro on macOS

### Local workflows

Use `cgrx.workflow.run(name, args)` for the built-in scenarios. They run in
the current Code Mode session and preserve normal tool access checks.

- `context` accepts a task, optional paths and a token budget (default 2400).
  Working memory is opt-in via `includeMemory:true`.
- `review` pairs the graph review with a test plan for the same base and limit.
  Keep the same workflow handle and pass `delta:true` to omit unchanged
  arrays from the next response. Merge only the listed unchangedSections
  from the previous result. This compresses results, not analysis work.
  Check partial flags, warnings, coverage gaps and continuation cursors.
- `tests` returns the test plan without running tests.
- `checkpoint` takes the normal working record fields and `confirm:true`.
  It reads back the ID, version, fact and source reference. Use `resume`
  with task_id to inspect a previous or uncertain write. Never replay it blindly.
- `transport` takes a confirmed Logic window ID in `id`. It reads the toolbar
  without starting playback. `vocal-check` also requires the exact project
  title in `title`, user permission for app audio and `authorizeAudio:true`.
  The only window must be playing and not recording. The output covers the
  entire app. Isolate vocals first if vocal-only metrics are required.

```js
const flow = cgrx.at(input.repo).workflow
const context = await flow.run("context", {task:input.task, budget:1600})
const measured = await flow.measure("status", {brief:true})
return {contextTokens:flow.tokens(context), statusTokens:measured.resultTokens}
```

`measure` accepts canonical read-only methods. Counts use o200k_base on
the arguments and result, excluding protocol wrappers and model context.
`tokens` counts raw strings or JSON, returning null above 256 KiB.
See [offline Audio Units](audio-tools.md) for a separate helper process.

The full computer opt-in exposes `cgrx.logic`. Build both helpers with
`scripts/build_freefall.sh`. Grant Accessibility to the host. Logic must
already be open and frontmost. Use `await cgrx.logic.windows()` to identify
the authorized project and bind its numeric ID and exact title.

```js
const project = cgrx.logic.bind(input.id, input.title)
return await project.run({mixer: true, track: "Test", volume: -6})
```

Send a single desired state. The native worker validates all fields, then
applies inspector, mixer, track, volume and plugin in that order. Omit
unneeded fields. The reply contains only `done` and `changed` counts. A
failure reports the current step. Earlier steps can persist. Inspect the
state before retrying. The worker stays alive until an error, disconnect
or `await cgrx.logic.close()`. Closing the worker leaves Logic open.

Single operations include `mixer.open()`, `mixer.close()`, the same methods
on `inspector`, `track.select(name)`, `track.volume(db)` and
`plugin.open(name)`. The last two require one selected track. `status()`
returns known panel states. `analyze()` summarizes accessible track rows
and selected names without capturing audio.

Experimental English AX layout. Panel state comes from the control bar.
Track rows accept AXRow and Logic's AXLayoutItem. Use the complete
Accessibility label such as `Track 2 “Audio Track”`. For a layout item the
worker checks the visible focus button under the pointer target and sends
a click directly to that Logic window. Offscreen or covered rows fail closed.
Track rows require a unique exact name,
AXSelected and a Volume slider. Volume requires matching numeric and displayed
dB values within the slider range and −90 to +6 dB. Plug-ins require an
existing exact-name button and a matching new window. Layouts hiding these
controls, truncated window titles and other localizations may fail. Never
infer coordinates from an error. Verify on a disposable project before use.
The native adapter uses the private macOS _AXUIElementGetWindow symbol.
The daemon test uses a separate in-memory UI and cannot operate Logic.

## Websites in isolated Chrome

Use `cgrx.browser` for web pages and Freefall for native macOS controls.
Both methods live inside the existing full-access macOS Code Mode daemon.
Each connection owns its own browser and tabs. Only enable these features
for trusted local clients. Read-only and reduced toolsets omit them.

Install Google Chrome and create a private environment for the browser worker:

~~~sh
uv venv --python 3.13 "$HOME/.local/share/cgrx/browser"
uv pip install --python "$HOME/.local/share/cgrx/browser/bin/python" playwright==1.66.1
export CGRX_BROWSER_PYTHON="$HOME/.local/share/cgrx/browser/bin/python"
export CGRX_BROWSER_ORIGINS="https://example.org"
~~~

Set both variables on the daemon before starting it. Use comma-separated
HTTP(S) origins including nondefault ports. Set `CGRX_BROWSER_ORIGINS="*"` to allow
all HTTP(S) sites, including local services. URLs containing credentials
remain invalid. Playwright launches Chrome over
a private CDP pipe with a temporary profile. There is no public debug port,
attachment to an existing profile, arbitrary page script or raw CDP method.
The origin list checks direct navigation requests and the current page before
interaction. It is not a network firewall. Resources and redirects may contact
other hosts. Treat all site content as untrusted and obtain authorization
for consequential actions. Earlier clicks remain applied on error.

Use the standard repo binding. Call `describe` for `browser` and use
`execute` with 1–32 ordered steps. All step arguments are strings.

~~~js
await cgrx.browser({steps: [["open", "https://example.org"], ["list"]]})
~~~

Clicks and fills show a separate pointer inside the page. Set `speed` alongside
`steps` to `fast` (default, up to 80 ms), `demo` (up to 400 ms) or `instant`
(no animation). Reduced motion skips the glide. The pointer ignores input
and stays visible between steps. New documents start with a centered pointer. It uses the same local artwork
as Freefall when available and a simple arrow otherwise. Page scripts can
observe the overlay. It never moves the system mouse.

- `list` returns up to 48 controls and headings intersecting the viewport.
  Use `scroll` with `top`, `bottom`, `up` or `down` to change it.
- `["click","button","Apply"]` uses the exact accessible name. For repeated
  controls supply a fourth, one-based match index in DOM order. Use the
  special role `summary` for HTML disclosure widgets. Clicks auto-scroll.
- `["fill","Name","Demo"]` fills a labelled field. Avoid private information.
- `["wait","Done"]` waits for exact visible text. `["verify","Saved"]`
  waits for a rendered text line starting with that prefix anywhere in the body.
  `["check","button","Menu","aria-expanded","true"]` checks an ARIA state.
- `open` navigates the selected tab. `new` takes a URL, `tabs` returns titles,
  `["tab","2"]` selects a one-based tab and `closeTab` closes the selection.
  Send `[["close"]]` alone to release the entire session. Disconnect also closes it.
- The worker times out after 40 seconds per batch. Recheck state before retrying.
  Use a single batch for predictable actions. Include checks and return only
  the data needed by the model.

Run the local browser test from the repo root with a built binary:

~~~sh
CGRX_BROWSER_TEST=1 CGRX_TEST_BINARY="$PWD/target/release/cgrx" \
  "$CGRX_BROWSER_PYTHON" -B scripts/test_browser.py
~~~

## Native macOS windows

For opt-in control of a single macOS window, launch a separate
[`cgrx computer` session](ui-observation.md#control-one-macos-window).
Its only underlying method is `cgrx.computer`. A private full-access macOS
daemon can also [enable Freefall alongside graph methods](ui-observation.md#control-one-macos-window).
Desktop access is disabled by default.

Code Mode is the **default** MCP interface for `cgrx serve`, `cgrx serve --multi-repo`,
and `cgrx daemon` + `cgrx connect`. It embeds a sandboxed QuickJS-NG runtime (`rquickjs`)
directly inside the `cgrx` Rust executable — no Node.js, separate config file, or
external bridge process is required.

Instead of injecting 28–45 discrete tool JSON schemas upfront (~6,000–12,000 tokens),
Code Mode exposes **3 compact MCP tools** (~400 tokens total):

1. **`execute`** — Run JavaScript in a **stateful per-connection REPL** with `cgrx.*`
   async helpers. Top-level variables persist across turns, allowing agents to filter,
   aggregate, and reuse graph results locally without flooding the context window.
2. **`search`** — Discover enabled `cgrx.*` methods (and optional saved workflows) by keyword.
3. **`describe`** — Inspect the TypeScript signature, argument types, and effect classification
   for any method or alias.

For legacy clients that call individual CGRX tools directly without inspecting `tools/list`,
pass `--mode classic` (or set `CGRX_MCP_MODE=classic`).

## Quick start

```sh
# Multi-repo stdio MCP server (Code Mode by default)
cgrx serve --multi-repo --toolset full

# Shared warm daemon (each `cgrx connect` client gets its own isolated REPL session)
cgrx daemon "$HOME/.cgrx-run/graph.sock" --toolset full
cgrx connect "$HOME/.cgrx-run/graph.sock"

# Read-only Code Mode (blocks memory writes and `run: true` / `remember: true`)
cgrx serve --multi-repo --read-only

# Print generated TypeScript declarations for the REPL API
cgrx schema --types --toolset full

# Legacy classic tool surface (fallback)
cgrx serve --multi-repo --mode classic --toolset standard
```

## Stateful REPL model

Inside `execute`, JavaScript runs in a persistent QuickJS-NG context bound to the current
MCP connection:

- **Persistent variables**: Top-level `const`, `let`, `var`, `function`, and `class`
  declarations (including object/array destructuring) persist across turns on `globalThis`.
  Re-declaring a name on a later turn updates it cleanly without `SyntaxError`.
- **Implicit or explicit return**: If the final statement is an expression (e.g.
  `({ freshness: s.freshness, count: hits.length })`), its value is returned automatically.
  Explicit `return ...;` is also supported.
- **Parallelism**: Use `await Promise.all([...])` for independent reads. With a
  [daemon registry](daemon.md#preload-and-watch-selected-projects), graph reads
  on separate project queues can overlap. Same-project requests and batches
  containing writes run in order.
- **Catchable errors & `.nothrow()`**: Failed tool calls reject with `CgrxError({ code, message, data })`
  which can be caught with `try { ... } catch (e) { ... }`. Every call also exposes
  `.nothrow()`, returning `{ ok: true, value }` or `{ ok: false, error }`.
- **Console capture**: `console.log(...)`, `console.warn(...)`, and `console.error(...)`
  are captured into the response `logs` array (bounded to 32 lines / 16 KiB).
- **Reset**: Pass `{"reset": true}` (optionally alongside new `code`) to clear all REPL
  variables and pagination handles.

### Example multi-turn session

Turn 1 — search for a symbol and inspect its file. Full responses use named objects.
Compact profiles return `cols` and `rows`. Keep the conversion inside the REPL.

```json
{
  "repo": "/work/app",
  "code": "const [s, g] = await Promise.all([cgrx.status({brief:true}), cgrx.search({query:'Router', limit:20})]); const top = g.matches?.[0] ?? (g.rows?.length ? Object.fromEntries(g.cols.map((key,i) => [key,g.rows[0][i]])) : null); const o = top ? await cgrx.outline({path:top.path}) : null; ({ freshness:s.freshness, top:top?.symbol, path:top?.path, outlineCount:(o?.rows ?? o?.symbols ?? []).length })"
}
```

Turn 2 — reuse `top` from Turn 1, count distinct direct callers on the returned page. A failed lookup returns its error code.

```json
{
  "code": "if (!top) return {ok:false, error:'no_match'}; const u = await cgrx.usages({symbol:top.symbol, path:top.path, symbol_ref:top.symbol_ref, depth:1, limit:20}).nothrow(); if (!u.ok) return {ok:false, error:u.error.code}; const v = u.value; const refs = v.rows ? v.rows.filter(r => r[v.cols.indexOf('relation')] === 'CALLS').map(r => r[v.cols.indexOf('source_ref')]) : v.usages.filter(x => x.relation === 'CALLS').map(x => x.source.symbol_ref); ({ok:true, callers:new Set(refs).size})"
}
```

## In-REPL API (`cgrx`)

All tools enabled by `--toolset` (and permitted by `--read-only`) are exposed on `cgrx`
(and on `api.cgrx` for compatibility):

- **Canonical names**: `cgrx.status()`, `cgrx.search_graph()`, `cgrx.get_outline()`,
  `cgrx.get_code_snippet()`, `cgrx.find_usages()`, `cgrx.trace_path()`,
  `cgrx.prepare_task_context()`, `cgrx.analyze_change_impact()`, `cgrx.validate_change()`,
  `cgrx.memory_recall()`, `cgrx.memory_record()`, etc.
- **Short aliases**: `cgrx.search`, `cgrx.outline`, `cgrx.snippet`, `cgrx.usages`,
  `cgrx.trace`, `cgrx.context`, `cgrx.impact`, `cgrx.architecture`, `cgrx.coverage`.
- **Memory namespaces**: `cgrx.memory.{recall, record, recordBatch, update, forget}` and
  `cgrx.sharedMemory.*` (automatically targeting `repo: "@shared"`).
- **Cross-repo calls**: `cgrx.at("/abs/other/worktree").search({ query: "..." })` targets
  another repository without changing the session's active default `repo`.
- **In-REPL discovery**: `cgrx.help(query?)` and `cgrx.describe(method)` inspect available
  methods without an extra MCP round-trip.

### Reviewing a change

Pass `next_cursor` back as `cursor` with the same base to page through
`total_changes` changed symbols. Restart from the first page after an edit or
a base revision change. Callers, test hints and findings can repeat between
pages and have independent limits. Check `partial`, `truncated` and
`coverage_gaps` even after the last symbol.

```js
const first = await cgrx.review_change({ base: "HEAD~2", limit: 50 });
const second = first.next_cursor
  ? await cgrx.review_change({ base: "HEAD~2", limit: 50, cursor: first.next_cursor })
  : null;
```

`baseline_scope` reports `changed_paths` when the review can use live callers
and read only changed historical files. Removals can require a `full` baseline.
`file_changes` gives Git line counts for tracked files with gaps in symbol
coverage. Markdown and CSS files have content hashes for change detection
and remain excluded from symbol analysis. Binary counts are null.
`parser_error_ranges` locates parse failures
by byte offset. Untracked files have no Git diff statistics.

Code Mode defaults to full responses. An explicit `--response-profile` or
`CGRX_RESPONSE_PROFILE` takes precedence. For search, outline and usages,
read the first page from `rows` using the matching `cols` names when present.
Use `rows.length` for the page size. The total count can include later pages.

## Token budgets, pagination & partial honesty

- Every `execute` response is measured in-process with CGRX's bundled `o200k_base`
  tokenizer against `budget` (default `1200`, range `256..=8000`).
- Oversize responses are retained in a per-connection LRU handle map (up to 8 handles) and
  returned as `{ handle, offset, truncated: true, next, json, partial }`. Fetch remaining
  pages with `{"handle": "...", "offset": next}` without re-running the script.
- If **any** underlying CGRX call during a turn reports `partial`, `truncated`, `more`,
  `page.has_more`, `status: "inconclusive" | "partial"`, or errors, the outer response
  sets `partial: true` even if the JS script filtered the payload.

Check `reasons` and `next_action` on incomplete results. A single turn can
contain several reasons. Tool errors take priority. For a paged output, read
the handle first and inspect the reassembled response for underlying reasons.

| Reason | Next action | How to proceed |
| --- | --- | --- |
| `pagination` | `fetch_next_page` | Reuse the query, snapshot and next offset from the underlying page. |
| `truncation` | `narrow_scope` | Reduce scope or adjust the underlying limit. |
| `incomplete` | `narrow_scope` | Check the tool's gaps and status. |
| `tool_error` | `inspect_errors` | Inspect the errors before retrying. Earlier writes may have succeeded. |
| `output_budget` | `read_handle` | Resume at byte offset `next`. This leaves the underlying `partial` flag unchanged. |

Run the [agent benchmark](benchmark-gate.md#native-agent-benchmark) to check
retrieval, response costs and cross-project latency.

## Trust boundaries & limits

- **Zero host escape**: QuickJS-NG runs with no filesystem, network, process, environment,
  timer, or module loader bindings. All host interaction flows exclusively through the
  policy-checked `cgrx` dispatcher.
- **Resource limits**:
  - `32 MiB` guest heap, `512 KiB` guest stack
  - `500 ms` guest JS CPU time per turn (paused while Rust executes CGRX queries)
  - `45 s` per turn, plus up to `120 s` total spent waiting for managed
    indexes to open or build on a cold multi-repository router. Concurrent
    opens count once. Warm queries and guest execution get no extra time.
    The runtime checks the deadline between calls and async steps. An active
    native call can finish later, and client timeouts still apply.
  - `32 KiB` program size, `64 KiB` `input` JSON size
  - `24` CGRX calls per turn, `4 MiB` aggregate intermediate payloads, `512 KiB` max result
- **Daemon isolation**: In `cgrx daemon` mode, each `cgrx connect` client owns its own
  `CodeModeSession` on its connection thread. Variables and handles never leak across
  clients and are freed immediately on disconnect.
- **Read-only policy**: `--read-only` (or `CGRX_READ_ONLY=1`) removes all write tools
  (`memory_record*`, `memory_update`, `memory_forget`, `update_quality_candidate_status`,
  `ingest_runtime_evidence`) and rejects `run: true` / `remember: true` on verification
  and assurance tools.
- **Optional saved workflows**: Pass `--store /absolute/private/dir` (`0700`) to enable
  `saveAs` and `workflow` persistence across restarts.
