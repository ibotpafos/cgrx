---
name: cgrx-code-discovery
description: Use the CGRX MCP for code discovery, architecture inspection, change verification and persistent project memory in local Git repositories. Trigger when work needs graph evidence, previous decisions or failures, reusable procedures, or task checkpoints; use direct text search for literals and configuration.
---

# CGRX code discovery

Use one registered `cgrx` MCP server across repositories. The user's instructions
and repository rules take precedence over this workflow. Select CGRX only when
graph relationships, impact analysis, or prior project context help the task.
Routine commands and self-contained edits do not require CGRX or project memory.

## Native Code Mode (default)

For an unfamiliar task spanning files, use `await cgrx.solve({task,budget:3000})`
when available. Check the returned paths against the intended target and
follow up on missing evidence. On older servers use `cgrx.context({task,budget:3000})`.
For a known working checkpoint, recall its exact task ID with
`include_code:false` before requesting any graph context.

For repeated code searches in one worktree, keep a single task when available.
Use `const job = cgrx.at(repo).task.prepare({intent})` and
`await job.call("search",{query,limit:12})`. Token Optimizer is on by default.
Resolve short references locally with `job.resolve("@1.0")` before using the
row's path, symbol and symbol_ref. Read original packets via `job.read(packet.same ?? packet.id)`.
Keep pagination and coverage warnings visible. Requery expired references.
Read dictionary-packed `rowsFrom` through `job.read(packet.id)`. Inspect
`review().diagnostics` for grouped causes and omitted counts. For known
TypeScript or Python module providers, use `cgrx.crossRepoGraph` when
available with explicit roots. Omit mappings for unambiguous TypeScript
package names or supply exact mappings. Use cgrx.dataFlow for direct
TypeScript argument and return transfers. Report unknown paths.
For related tasks reuse one bound proxy and contextKey, resolve packet.peer
with job.read, and check job.run().review for partial coverage. Report import evidence
separately from proven calls.
Use `optimize:false` when consuming the original schema. Direct reads and
local filtering remain available on older servers.

On versions exposing `job.run`, use one call for ordered analysis, planning,
test selection, review and verification preview. Check every partial stage.
After a failure inspect diagnosis and recovery, including on thrown errors.
If rollback is unconfirmed, inspect the worktree before retrying.
Use `job.save({key,confirm:true})` only for authorized progress checkpoints.
Restore on a fresh matching job and recheck the worktree before new actions.
Recalled summaries never authorize edits or execution. Use `job.learn` for
confirmed, non-sensitive code lessons and corrections. Never infer provider
costs from compressed response sizes.

By default, CGRX exposes 3 compact tools: `execute`, `search`, and `describe`.
Prefer batching related graph and memory reads inside `execute` rather than making
many sequential tool calls:

- **Bind `repo` once per session** (or pass `repo` on `execute` with the canonical
  `git rev-parse --show-toplevel` path). Use `cgrx.at("/abs/other/repo")` for
  cross-repo reads inside the same script.
- **Stateful JS REPL**: Top-level `const`/`let`/`function` declarations persist across
  `execute` turns. Filter large results in JavaScript and return only the distilled
  object or expression. Pass `{"reset": true}` after compaction or handoff.
- **Parallelism & error handling**: Batch independent reads with `Promise.all([...])`.
  Use `.nothrow()` (returns `{ ok, value | error }`) or `try/catch` around probes that
  may fail so one miss does not abort the script.
- **Discovery**: Call `search` / `describe` (or `cgrx.help(query)` / `cgrx.describe(name)`
  inside `execute`) before guessing unfamiliar arguments.
- **Shortcuts**: Canonical names (`cgrx.search_graph`, `cgrx.get_outline`, `cgrx.find_usages`,
  `cgrx.trace_path`, `cgrx.get_code_snippet`, `cgrx.prepare_task_context`, `cgrx.validate_change`)
  plus short aliases (`cgrx.search`, `cgrx.outline`, `cgrx.usages`, `cgrx.trace`, `cgrx.snippet`,
  `cgrx.context`, `cgrx.impact`) and `cgrx.memory.*` / `cgrx.sharedMemory.*` are available.
- **Honesty**: Always inspect `partial`, `errors`, and `truncated` on the `execute` response.
  For paginated output (`truncated: true`), fetch remaining slices with `{"handle":"...","offset":next}`.

If the server was explicitly started with `--mode classic`, invoke the individual tools
listed below directly.

## Local bundles

MCP first. Use native tools with the canonical repo when listed and authorized.
Keep single reads direct. Inspect freshness, partial results and individual errors.

- Start discovery with `search_bundle` (includes brief status). Auto selects
  search for a symbol and adds task context for a phrase. Set mode to
  `bundle` for broader context or `search` for a narrow lookup.
- Group up to eight independent same-repo reads in `batch` with
  `{"calls":[{"name":"get_outline","arguments":{"path":"src/main.rs"}}]}`.
  Includes status and supports scoped `memory_recall`. Keep exact checkpoint
  recovery separate. No writes, nested batches or repo overrides.
- For repeated reads use `context_delta` with ranges such as
  [{"path":"src/main.rs","start":1,"end":60}] (tracked source, 1-based,
  inclusive). Keep the same ranges. Never echo file bodies into items.
  After edits use `workspace_delta` with compact=true, model_view=true for status, numstat
  and diff checks together. Use model_view=true for full digest tables.
  Give either tool a unique chat/task scope for automatic snapshots.
  Review complete responses. Use reset=true after compaction, handoff,
  truncation or a missed response. Without scope, omit previous for full
  results. Verify changed hunks, final diff and untracked files from source.
  Auto search widens paginated hits and adds context for missing symbols.
  Inspect remaining pages or gaps directly. Avoid duplicate status reads.
- Run verbose tests locally via `cgrx-local check -- <command> [args...]`.
  This also detects local CI jobs/checks JSON. Inspect retained logs for
  failures or gaps. Keep the original exit code and required CI gates.
  Use `test_summary`, `ci_summary` and `job_summary` on available sanitized
  inputs. Keep one watcher. Never infer passing gates from incomplete data.
- If MCP is unavailable, use authorized `cgrx-local OP` with JSON stdin
  (`workspace_delta --model-view` for display, JSON for snapshots) or normal
  tools. Respect denials. Use `cgrx-savings` for requested audits only.

When using an explicitly configured daemon, keep each connection's handles
and delta history separate. Reconnect with a new status and reset deltas.
If a connection drops during a write, verify durable state before retrying.

## Bind every request

Resolve the absolute canonical Git worktree root with
`git rev-parse --show-toplevel`. Pass that root as `repo` on every project call.
Never pass a subdirectory or another repository's root.

For explicitly shared local memory, use `repo: "@shared"` on memory tools
when their schema advertises it. This scope needs no Git root or `status`.

Use the initial status from a bundle when it covers the scope. Otherwise
start with `status(repo, paths_or_scope=[relevant_path])`. Confirm the revision,
graph generation, freshness, changed paths, and coverage state. Repeat after
switching repositories or after source changes when later evidence depends on
the refreshed graph.

For a checkpoint-only resume in a known worktree with a known task ID, you may
skip `status` and call
`memory_recall(repo=..., memory_kind="working", task_id=..., include_code=false)`.
Omit `query` and `id`, and leave `include_history` false. All other memory
operations in a worktree and graph work follow the status-first workflow.

When checking a server update, inspect `status.server`: its `pid` and optional
`build_id` identify the running process. Compare the build ID with the installed
build receipt; a null ID means the binary was not stamped. Repository revision
and graph freshness do not identify the executable serving the chat.
An absent `server` object can indicate an older implementation. Replacing the
installed binary or successfully probing a separate process does not verify
the chat's live connection; check status through that chat after restarting
the MCP client and confirm that its advertised tools include the new arguments.

## Pick the task tool

After status, choose the live tool for the current goal. Start unfamiliar work
with `prepare_task_context`, plan targets with `prepare_change_plan`, and
use `prepare_edit_bundle` for verified ranges before editing. Inspect
`reference_hints` as unverified matches. Find patterns with
`find_implementation_examples`. For sanitized logs use `diagnose_failure`
to locate a failure or `prepare_fix` to propose a repair. Review diffs with
`review_change`, design regression cases with `generate_test_plan`, and preview
checks with `validate_change`. Execute only authorized checks and report actual
results. Skip redundant calls. Reconcile uncertain writes before any retry.

## Gather evidence

Select only the evidence operations needed for the question; the following
are available steps, not a mandatory four-call sequence:

1. `search_graph` with a symbol or intent and a small limit.
2. `trace_path` from a returned definition, initially at depth 1.
3. `get_code_snippet` for definitions behind material claims.
4. `check_index_coverage` for every evidence path used in the conclusion.

For intent-first call discovery, use the global `cgrx` MCP's `papr_search_calls`
in a worktree with a Papr index; see [Papr candidate search](references/papr.md).
For a known callee, use `trace_path(direction="callers")` or bounded usages.

Use `get_outline` for file structure, `find_usages` for bounded references,
`get_architecture` for package and symbol topology, and `suggest_refactors` for
candidate refactors. Treat returned limits and `truncated` as real boundaries;
narrow the request instead of inventing pagination fields.

When `search_graph` advertises pagination, follow `page.next_offset` with
`offset` and pass `expected_snapshot=page.snapshot_id`. On a stale snapshot,
refresh status and restart from the first page. Identifier tokens match
compound names; `include_body` also searches function bodies.

For syntax patterns, use `search_graph` with `match_mode: "ast"`, an explicit
`language` (`rust`, `typescript`, `python`, or `go`), and a query such as
`fetch($ARG)`. Inspect `ast_matches.spans`, `ast_matches.source_hash`, and
`ast_scan.partial`.
Use AST mode only when the live tool schema advertises `match_mode`; an older
server may ignore an unknown argument and perform lexical search instead.
These are syntax matches within indexed definitions; use tracing or usages to
verify callee identity. Read [structural search limits](references/budgeted-context.md#structural-search)
before treating an empty or partial result as evidence.

Carry the returned `symbol`, `path`, and `symbol_ref` together when selecting a
definition with `get_code_snippet`, `trace_path`, or `find_usages`. Select the
correct definition span from `search_graph` or `get_outline` when names repeat.
Treat `symbol_ref` as opaque and bound to that repository's index snapshot;
never derive it from a name or node ID. After `cgrx.symbol_ref_not_found`, refresh
status and rediscover the definition. Older servers without `symbol_ref` need a
unique symbol/path match; inspect ambiguity instead of choosing the first match.

For import or declaration dependency questions, use `find_usages` with an
explicit `scope.relation_kinds` such as `IMPORTS` or `REFERENCES`, depth 1, and a
small limit. Select the destination's syntax definition. An import binding may
have no definition `symbol_ref`; do not turn its source site into a selector.
`IMPORTS` and `REFERENCES` establish dependency identity, not a `CALLS` callee.
Keep type, value, and `typeof` uses distinct and inspect owned coverage gaps for
unsupported module configuration, shadowing, merges, or dynamic dispatch.

When supported by `trace_path`, use `scope.relation_kinds: ["CONTAINS"]` to
inspect source-proven nesting. A shared symbol-name prefix is not containment
evidence. Check coverage and source ranges before relying on the relation.

Decode compact `cols`/`rows` responses by their returned column names. Preserve
evidence, coverage, and truncation fields just as with the `full` profile.

Read source directly when coverage is partial, unknown, excluded, or stale,
when an answer is ambiguous, or when a relation looks suspicious. Use direct
text search for literals, generated files, configuration, and relationships the
graph does not model. A missing graph edge is not proof that code is unused.

## Use project memory

Recall memory when previous decisions, failed attempts, or
continuation state could affect the task. A Git task does not by itself require
recall or recording. Save only useful verified decisions, failures, reusable
procedures, or meaningful checkpoints; routine command success needs no entry.
Correct existing records rather than duplicating them. Report unavailable memory
without treating it as empty, and continue without inventing saved results.

When recall is useful, use `memory_recall` for relevant decisions, failed
approaches, procedures or task checkpoints when the server advertises it.
Follow [Recall relevant context](references/agent-memory.md#recall-relevant-context)
for the initial search and any source lookup.
An available fragment can return a current `code.symbol_ref`; carry it with
`code.symbol` and `code.path` into tracing, usage lookup or a full snippet.
For changed or moved code, inspect any returned `code.candidates` using their
own selectors before updating the memory. Candidates keep the saved assertion
stale until explicitly rechecked. Code can be shortened or omitted to fit the
budget while retaining the fact; respect all truncation flags.
Verify recalled assertions against current evidence and respect source
freshness; memory does not override the current user or repository rules.

Save useful durable outcomes with `memory_record`, correct them with
`memory_update`, and use `memory_forget` when a record should be removed.
Use `semantic` for facts and decisions, `episodic` for distinct attempts,
`procedural` for reusable workflows, and `working` for task checkpoints.
Bind code-backed records to the discovered `symbol`, `path`, and current
`symbol_ref`; CGRX saves the source fingerprint and exact ranges. Rediscover
the symbol before updating a record after source changes.
Read [agent memory](references/agent-memory.md) when recalling or saving context
for provenance, expiry, version checks and the repeated-failure workflow. When
a symptom looks familiar, recall procedures before the next attempt.
On `cgrx.memory_write_uncertain`, reconcile the returned ID and expected version
before repeating a mutation; a failed commit may already be durable.
Semantic recall indexes only eligible current records; backfill preserves
assertions and history and publishes a verified copy before returning results.
After a crash, an unavailable primary with recovery copies requires a verified
backup; do not treat it as empty memory or promote an unconfirmed copy.

## Prefer established dependencies

When a substantial infrastructure or UI choice warrants research, evaluate maintained,
license-compatible libraries that solve the exact need. Prefer a pinned library
when it materially reduces custom logic and its security, size, performance, and
maintenance costs fit the project. Record the choice and upstream license.
Implement custom code when the available libraries fail the project's offline,
security, bundle-size, performance, or API requirements.

## Report verified conclusions

Keep revision/generation, evidence paths, source hashes or spans when relevant,
and coverage gaps with the conclusion. Separate proven graph evidence from
inference. Confirm suspected defects with source and compiler or test results.

For working-tree review, read
[change verification](references/change-verification.md). For a broad task that
needs bounded context, read
[budgeted context](references/budgeted-context.md).

Do not place source, credentials, raw queries, snippets, or handles in usage
logs. Handles are session-bound: use only handles returned by the current live
server for the same repository.

## Quality finding review

Quality triage and change verification tools require the `full` toolset.
Use `get_candidate_details` for evidence and graph impact. Re-list stale
findings, review the diff, and run the repository's relevant checks before
reporting a finding fixed. Use `update_quality_candidate_status` to record
the review decision.
