# Smart Context ranking

Use `await cgrx.solve({task:"fix audio playback",budget:2400})` for one read-only
task brief. It gathers candidate entry points, dependencies, consumers,
related tests and test hints, relevant repository memory, and similar
implementations. Use `cgrx.at(repo).solve(...)` to select a worktree.

The budget applies to the complete returned JSON and accepts 512–8000
o200k tokens. Rows retain their graph evidence and available source snippets
are capped at 512 characters each. Check `partial` and `constraints` for
coverage gaps, missing evidence, and cuts to fit the budget. An examples
packet must match the context snapshot. The test rows are discovery evidence
and test hints are unverified paths.

Smart Context prioritizes which source excerpts to include under a task's token
budget. The optimizer retains row metadata and makes omitted excerpts available
through full local retrieval.

In Native Code Mode, use `const job=cgrx.at(input).task.prepare({intent:"fix audio playback",sourceBudget:500})`.
Call `await job.analyze()` or `await job.plan()`. The default excerpt allowance
is one third of the task's per-step budget. The optimizer keeps a smaller
representation when possible and can fall back to the original response.
Use `job.feedback("src/Engine.ts",true)` to influence later selections.
Call `job.resolve(row.sourceFrom ?? row.symbol_ref)` on short references to
read the original source and full identifiers within the same task.
Full results are local to the task. For explicit sharing of technical findings
across workers, see [research cache](research-cache.md).

`createFocus(intent, paths)` creates a ranker for one task. Pass the task text
and an optional array of exact, repository-relative paths. The ranker strips
leading `./` from paths and matches task terms against path components and
symbol names, including camel-case words. Explicit paths receive a priority
boost, and repeat excerpts from the same file receive a small penalty within
each ranking. Original row order breaks score ties.

`focus.rank(rows, budget)` returns original row indices in priority order.
Rows can provide `path`, `symbol` (or `name`), and `source`. The ranker uses
the host's `tokens(text)` helper to measure each excerpt. Rows with unavailable
source or token counts are skipped, as are excerpts that exceed the remaining
budget. The budget counts source text. The optimizer accounts for metadata and
serialization when it constructs the response.

`focus.feedback(path, helpful)` boosts a file when `helpful` is `true` and
lowers its priority when `false`. The latest judgment for a path applies to
subsequent rankings on that instance. Feedback stays in memory for the task.

Run the standalone checks with `node scripts/test_focus.mjs`.

Optimized `job.analyze()` can prefetch one complete definition for a related
dependency, caller, or test. It scores candidates from the current context
against the task text and prior feedback. It respects explicit paths and uses
at most a third of the source allowance for the supplemental result, which
appears in `context.prefetched`. The supplemental lookup gets a 512-token
context budget. The definition must match the predicted path and symbol and
come from the same repository snapshot. A failed, oversized, or changed result
is skipped. Feedback carries between jobs with the same normalized intent on
the same worktree proxy and expires when that proxy is discarded.

Optimized analysis and calls to `search` or `outline` share identical in-flight
requests on that proxy. Analysis that includes memory uses separate requests.
A later graph call can reuse a
complete response after a lightweight status read confirms the same pinned
snapshot and an empty changed-path list. Watched worktrees receive a fresh
sequential graph query. Use `job.call(method, args, {fresh:true})` to force a
backend read. `job.summary().optimizer.requestsReused` counts skipped
requests. The existing peer manifest can compact an exact result already
available to a peer. It matches the worktree and a digest of a newly read
result. For dependency-validated findings across independent processes, use
the research cache.

`job.importUsage(receipts)` accepts a JSON array of 1–128 usage receipts you
have from a provider or approved export. A receipt includes `eventId`,
`model`, `input`, and `output`. It can include `provider`, `cached`, and
either the billable `usd` or `usdPerMillion` rates in input, output, cached
input order. The cached count is included in input. Import is atomic.
An identical receipt with the same provider and event ID is counted once.
A conflicting receipt rejects the batch. `job.usage(receipt)` accepts a single
manual entry with an optional event ID. `job.summary().totalUsd` is null if
any receipt lacks a known price or billable amount. CGRX tool
response tokens are tracked separately and do not supply model usage.
