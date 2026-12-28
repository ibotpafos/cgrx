# Native Code Mode for CGRX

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
- **Parallelism**: Use `await Promise.all([...])` to batch independent CGRX calls in one turn.
- **Catchable errors & `.nothrow()`**: Failed tool calls reject with `CgrxError({ code, message, data })`
  which can be caught with `try { ... } catch (e) { ... }`. Every call also exposes
  `.nothrow()`, returning `{ ok: true, value }` or `{ ok: false, error }`.
- **Console capture**: `console.log(...)`, `console.warn(...)`, and `console.error(...)`
  are captured into the response `logs` array (bounded to 32 lines / 16 KiB).
- **Reset**: Pass `{"reset": true}` (optionally alongside new `code`) to clear all REPL
  variables and pagination handles.

### Example multi-turn session

Turn 1 — status + parallel search & outline, returning only the distilled summary:

```json
{
  "repo": "/work/app",
  "code": "const [s, g] = await Promise.all([cgrx.status({brief:true}), cgrx.search({query:'Router', limit:20})]); const top = g.matches[0]; const o = top ? await cgrx.outline({path:top.path}) : null; ({ freshness: s.freshness, top: top?.symbol, path: top?.path, outlineCount: o?.symbols?.length ?? 0 })"
}
```

Turn 2 — reuse `top` from Turn 1, inspect usages with `.nothrow()`, and save a memory fact:

```json
{
  "code": "const u = await cgrx.usages({ symbol: top.symbol, path: top.path, limit: 20 }).nothrow(); ({ ok: u.ok, callers: u.ok ? u.value.usages.length : 0 })"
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

Inside Code Mode, underlying CGRX calls automatically default to `ResponseProfile::Full`
so JavaScript always sees structured fields (`.matches`, `.symbols`, `.usages`, `.nodes`)
rather than compact table encodings.

## Token budgets, pagination & partial honesty

- Every `execute` response is measured in-process with CGRX's bundled `o200k_base`
  tokenizer against `budget` (default `1200`, range `256..=8000`).
- Oversize responses are retained in a per-connection LRU handle map (up to 8 handles) and
  returned as `{ handle, offset, truncated: true, next, json, partial }`. Fetch remaining
  pages with `{"handle": "...", "offset": next}` without re-running the script.
- If **any** underlying CGRX call during a turn reports `partial`, `truncated`, `more`,
  `page.has_more`, `status: "inconclusive" | "partial"`, or errors, the outer response
  sets `partial: true` even if the JS script filtered the payload.

## Trust boundaries & limits

- **Zero host escape**: QuickJS-NG runs with no filesystem, network, process, environment,
  timer, or module loader bindings. All host interaction flows exclusively through the
  policy-checked `cgrx` dispatcher.
- **Resource limits**:
  - `32 MiB` guest heap, `512 KiB` guest stack
  - `500 ms` guest JS CPU time per turn (paused while Rust executes CGRX queries)
  - `45 s` wall-clock timeout per turn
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
