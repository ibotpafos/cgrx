# Changelog

## Unreleased

- Select native windows and dialogs by ID in Code Mode, capture individual
  windows and send window-relative pointer actions. Keep the pointer visible
  between actions in native apps and Chrome.

- Add an optional [Chrome DOM worker](docs/code-mode.md#websites-in-isolated-chrome)
  to native Code Mode on macOS. Configure `CGRX_BROWSER_PYTHON` and
  `CGRX_BROWSER_ORIGINS` to enable `cgrx.browser` independently of Freefall.

- On macOS, use [`cgrx computer PID /absolute/venv/bin/python`](docs/ui-observation.md#control-one-macos-window)
  to control one window through a dedicated Native Code Mode connection.
  Build the optional Freefall adapter with `scripts/build_freefall.sh`.
  Requires the Freefall Python environment and Accessibility access.
  Window capture is opt-in. Set `CGRX_COMPUTER_PYTHON` on a private full-access
  macOS daemon to enable `cgrx.computer({pid, steps})` for all its Code Mode clients.
  Use `cgrx.desktop.app(pidOrName)` for up to four concurrent app sessions.
  Add opt-in live window observation, short-lived accessibility caching, control
  references, waits, captions, three pointer speeds and Escape cancellation.
- Restore `ui_find_source` on shared Native Code Mode daemons while retaining
  support for classic graph connections.

- Replace the external Node.js `scripts/code-mode/` bridge with **Native Rust Code Mode**
  (`crates/cgrx-code-mode`, embedded QuickJS-NG via `rquickjs 0.15.0`) as the default MCP
  interface across `cgrx serve`, `cgrx serve --multi-repo`, and `cgrx daemon` + `cgrx connect`:
  - Exposes 3 compact tools (`execute`, `search`, `describe`, ~441–488 tokens vs 6,977 classic).
  - Provides a stateful per-connection JS REPL with persistent variables, `Promise.all`,
    catchable `CgrxError` / `.nothrow()`, `cgrx.*` aliases, `cgrx.memory.*`, `cgrx.sharedMemory.*`,
    cross-repo `cgrx.at(repo)`, in-process `o200k_base` token budgeting, and automatic pagination.
  - Preserves the legacy 28–37+ tool surface via `--mode classic` / `CGRX_MCP_MODE=classic`,
    adds `--read-only` / `CGRX_READ_ONLY=1`, and adds `cgrx schema --types`.

## v0.1.0-alpha.31

- Send up to eight targets to `verify_change` in one worktree. A warm
  verifier can reuse passing checks and retry surviving mutations. Use
  `scripts/verify_session.py` to retain a private Core in a sandbox.

- Add `verify_change` to the optional quality tools. Preview edge cases,
  run independent checks and bounded risk-based mutations concurrently,
  and reuse successful checks in a warm server with `cache_revision`.

- Add optional `find_edge_cases`, `verify_patch_independently` and
  `mutation_check` tools. Configure independent tests separately from
  the ordinary quality suite and enable execution explicitly per request.

- Index enabled Codex skills per worktree, rank skills and sections with
  local E5, and include relevant rule text in prepared context. Opt into
  global rules with a reviewed manifest and `--repo @global`.
- Multi-repository MCP clients can request repeat-read deltas with
  `_meta["cgrx/delta"]`. Existing callers continue to receive full results.

- Add read-only project rule routes through `cgrx rules startup` and
  `cgrx rules read`. Keep unlisted instructions verbatim and reject stale
  source digests.

- Load selected Markdown sections or a heading outline from local skills. Keep
  full-file version checks and share identical section selections in a batch.

- Group skill catalog search and instruction loading in one `skill resolve`
  call. Reuse shared instructions and return close matches for explicit selection.

- Add an opt-in local skill catalog with scoped search and version-checked
  Markdown loading. Set up a trusted JSON manifest to use `cgrx skill search`
  and `cgrx skill load`.

- Parse generic TypeScript tagged templates such as Prisma's typed raw queries.
  Keep exact imported call sites inside inline arrow callbacks under their
  named lexical owner.

- Resolve cross-file TypeScript calls to the implementation of an overloaded
  function. CGRX rebuilds existing graph indexes on first use after upgrading.

- Add an optional local Code Mode bridge for bounded JavaScript, typed MCP
  discovery and reusable workflows. Configure a separate client entry to opt
  in. Existing daemon and MCP settings are unchanged.
  Set `repos` to share a read-only bridge across registered worktrees
  with separate results and workflows.

- Enable `run_task` with the optional quality tools to evaluate one target,
  test a candidate on temporary copies and return a patch for review
  in one request. Verified project memory requires both
  operator and caller opt-in. No client or worktree is changed automatically.

- Opt in to three full multi-repository tools with `CGRX_QUALITY_TOOLS=1`.
  Check explicit criteria, compare proposed AST edits against a control
  and verify a repair candidate. Execution needs trusted per-file checks
  and an explicit request. No patch is applied automatically.

- Opt in to predictive context and worktree-local relationship history with
  `prepare_task_context(intelligence=true)`. Preview bounded, hash-checked
  AST replacements through `prepare_edit_bundle(edits=[...])`. Requests
  without these fields retain their existing behavior. No migration needed.

- Registered worktrees process requests independently. The daemon now waits
  for demand before rebuilding the code similarity index after edits and
  delays background updates under load. Existing registry files still work.
  The first similarity query after a change can take longer.

- Opt in to a local project registry with `cgrx daemon SOCKET --registry FILE`.
  CGRX warms registered graphs, coalesces file events and refreshes resident
  worktrees during idle time. Requests still verify freshness. Without the
  option, graphs continue to load on demand.

- On Unix, `cgrx daemon` retains refreshed worktree graphs across MCP
  connections. Use `cgrx connect` or pass `--socket` to `cgrx ui --repo`
  to opt in. Connection handles and local bundle deltas remain separate.

- Start `cgrx ui` with `--repo /absolute/root` to map sanitized DOM and React
  evidence to graph candidates with `ui_find_source`. The client supplies the
  selected element's identifiers. Existing screenshot-only sessions are unchanged.

- Add an optional local `cgrx ui` stdio server for screenshot metadata,
  changes and baseline checks. Stage the pinned Freefall observation subset in
  an isolated environment before use. Existing MCP registrations are unchanged.

## v0.1.0-alpha.30

- Multi-repository status retries once after a graph worker disconnects. Usage
  reports now separate admission delay, partial and empty results, and analysis
  cache observations. Existing logs remain readable.
- Task context can suggest unverified source references when callers are missing.
  Memory search favors records covering all distinct query words. No migration needed.

## v0.1.0-alpha.29

- Release checks verify that the source tree and packaged CLI omit the
  removed visualizer. Builds with the interface still require GPU evidence.

- Improve memory recovery, MCP request handling and bounds on large inputs.

- Watched TypeScript and TSX edits refresh faster by reusing validated
  module paths and following re-exports through the affected files.
  No configuration change is needed.

- Repeated MCP reviews, test plans and validation requests share HEAD impact
  analysis after a fresh worktree check. Inspect `analysis_cache_hit` to see
  reuse. No configuration change is required.

- Impact analysis, review, test planning and validation now follow callers
  from changed definitions. New calls in the same diff can replace import
  hints with verified evidence. No configuration change is needed.

- After restarting standard or full MCP, use `prepare_fix` with a sanitized
  diagnostic to explore fixes and `generate_test_plan` with a local diff
  to plan regression tests. Both leave files untouched and checks unexecuted.

- After restarting standard or full MCP, use `review_change` to triage
  local diffs and `find_implementation_examples` to find reusable code.
  Oversized change scans prioritize definitions while reporting partial coverage.

- Speed up repeated TypeScript graph checks for `diagnose_failure` and
  other MCP requests. No configuration change is needed.

- Use `prepare_edit_bundle` to inspect verified source ranges before edits
  and `diagnose_failure` to locate compiler errors or stack frames in source.
  Both are available in standard and full MCP after a server restart.

- Refresh existing TypeScript and TSX files incrementally after the initial
  worktree rebuild. Unaffected TypeScript relations stay available across
  edits. Changes to resolution inputs still trigger full reconstruction.

- Speed up graph refresh after TypeScript edits by sharing path checks
  within each resolution pass. No configuration change is needed.

- Set `graph_tests` in a trusted worktree's validation configuration to
  reuse successful isolated TypeScript tests after unrelated source edits.
  Incomplete import graphs fall back to normal incremental validation.

- Use `validate_change` with `run: true` and `incremental: true` to reuse
  successful checks in the current worktree session. Omit `incremental`
  for fresh results after external changes.
- Status and change reports now filter TypeScript resolution probes against
  Git, avoiding validation plans caused solely by ignored generated files.

- Preview tests and checks with `validate_change` in standard or full MCP.
  To execute them, configure `CGRX_VALIDATION` on a trusted local server and
  request `run: true`. Review failures, skipped checks and coverage gaps.

- After editing, call `analyze_change_impact` in standard or full MCP to
  review affected definitions, callers, possible contract changes and tests.
  Supply a Git revision in `base` to include committed changes.

- Call `prepare_change_plan` in the standard or full MCP toolset to review
  candidate edits, dependencies, callers, usage examples and tests from one
  graph snapshot. It accepts the same arguments as `prepare_task_context`
  and does not apply changes or run tests.

- Multilingual task searches can now use frequent words from the project's
  function names. The next background pass adds term vectors to the existing
  E5 cache. No manual reindex is needed.

- With cached E5, `prepare_task_context` builds a function index in the
  background and saves vectors in the repository state directory. Restarts
  and graph refreshes reuse unchanged summaries. Search can find definitions
  beyond the initial shortlist. Check `vector_index` for progress, reuse and
  persistence. No setup changes are required.

- `prepare_task_context` now ranks code using the locally cached multilingual
  E5 model, the term index and graph links. The response reports the active
  search mode in `semantic`. No model cache is required for lexical search.

- Call `prepare_task_context` in the standard or full MCP toolset to collect
  source, callers, dependencies, tests and project memory in one bounded response.
  Task descriptions rank combined matches in identifiers, paths and source.
  Related test filenames appear as hints even for anonymous test callbacks.
  Description searches reuse an in-memory term index and recognize common
  Russian development terms in queries for English identifiers. Memory
  recall still uses the original description.

- Open large TypeScript worktrees faster by indexing filename case once per dependency check pass and avoiding duplicate import and reference resolution on refresh. No reindex or configuration change is needed.

- Speed up repeated TypeScript worktree checks and large MCP `status` reports.
  Removed untracked files now disappear from excluded-path counts on refresh.
  No configuration changes are required.

- Speed up repeated worktree checks on larger repositories by keeping Git's directory cache in a disposable copy of the index. No setup is required.

- Avoid rebuilding the TypeScript graph for unchanged asset imports. Newly discovered ignored files stay out of the source graph until Git reports them.

- Repeat lexical searches on the same graph without rescanning all symbols. After the first quality request, detected edits wake background analysis immediately.

- Read up to 16 definitions with one `get_code_snippet` request. Supply a file hash and replacement per symbol to preview one verified patch across files.

- Multi-repo memory searches and ordinary records can use a verified snapshot without loading the graph. No settings change is required.
- Keep the next MCP request intact after rejecting an oversized frame.

## v0.1.0-alpha.28

- Preserve TypeScript call edges when an installed config link points to the declared workspace package.

## v0.1.0-alpha.27

- Check an existing worktree memory store with `cgrx memory verify --json`.
- Limit MCP memory recall to an update-time window on project or shared memory.
