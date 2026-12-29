# Agent skill

## Check intent and proposed repairs

### Single-request workflow

Use `run_task` when you know the target and can express the intended outcome
as source literals plus a trusted behavioral test. The tool uses the quality
settings below. With no `run` it only previews the plan and source criteria.
The following example checks a local replacement.

~~~json
{"repo":"/work/app","path":"src/cart.ts","symbol":"total",
 "required":["subtotal * 21"],"forbidden":["subtotal * 20"],
 "change":{"kind":"number","before":"20","after":"21","count":1},"run":true}
~~~

The server resolves one verified definition, reports test hints and consumer
counts, checks the current literals and prepares a syntax-checked candidate.
It executes the control once and checks the candidate separately. If no
`change` is supplied and the control fails, it can attempt the single-line
HEAD repair described below. An already passing control with no proposal
does not trigger a revert. Each request tries at most one candidate.

Inspect `criteria`, `candidate_criteria`, `control`, `candidate`, `status` and
`partial`. A verified candidate must pass both its criteria and the configured
check. `regression` means a passing control and a failing candidate.
`intent_failed` means the candidate misses a literal criterion even though
its check passed. Failed or inconclusive runs withhold patch ranges.
Review the candidate, confirm its before hash and apply it separately.
Graph coverage can remain partial even when a test passes.

To record a verified outcome, the operator must set `CGRX_QUALITY_MEMORY=1`
and the caller must explicitly request `run:true, remember:true`. Only the
worktree's memory receives a fact with the target, verdict and tested digest.
It states that no patch was applied. If `memory.status` is `unconfirmed`,
reconcile the original write using its ID or the digest before retrying.
Never enable memory for a read-only task.

### Individual operations

Set `CGRX_QUALITY_TOOLS=1` on a full multi-repo server or daemon, restart
it and allow the desired tools in the client. Provide an absolute Git
worktree `repo`, exact relative `path` and indexed `symbol`. Ambiguous,
partial or stale target definitions are rejected. The default is preview.

- `verify_intent` checks up to 16 literal `required` and `forbidden` strings
  in the definition. The boolean criteria list follows required then
  forbidden order. `matched` means the textual checks passed. Comments can
  also match. `verified` also requires the configured check to pass.
  Translate the task into explicit assertions and tests first.
- `predict_breakage` takes one `change` with `kind`, `before`, `after` and
  `count` as in structural edits. Review graph consumers, unverified references,
  potential tests and coverage flags. An empty list cannot establish safety.
  With execution enabled, a passing control followed by a failing candidate
  reports `regression`. A failing control reports `baseline_failed`.
  `checks_passed` covers only the configured checks.
- `self_healing` tests an optional AST `change`. If omitted, it proposes
  restoring a single changed line in the selected definition from HEAD.
  Other changes in that file can prevent the automatic proposal. Require
  `verified_candidate` for evidence of a failing control and a passing fix.
  Inspect whether the fix preserves intended behavior before applying it.
  A revert may undo a desired change. The client must recheck the file
  digest and apply a reviewed patch separately. Byte ranges are half-open.

For example, to check a proposed replacement before editing:

~~~json
{"repo":"/work/app","path":"src/cart.ts","symbol":"total",
 "change":{"kind":"number","before":"20","after":"21","count":1},"run":true}
~~~

### Boundary cases, independent verification and mutation tests

These multi-repository tools use the full toolset and `CGRX_QUALITY_TOOLS=1`.
Pass an absolute `repo`, a repository-relative `path` and an exact `symbol`.
All three require a fresh, complete definition. They leave the source intact.

Use `verify_change` to combine these checks for one target. First request a
preview to see the suggested boundary cases and planned depth. After editing,
send the same target with `run: true` to execute both configured suites.

~~~json
{"repo":"/work/app","path":"src/cart.ts","symbol":"total","run":true}
~~~

The independent comparison runs alongside the local suite. Mutations run
in pairs after a passing local control. The risk heuristic selects one, two
or four comparisons per definition. Locking, copying, versioning, numeric
conversion or four or more comparison sites select the highest depth.
Inspect `planned`, `killed`, `truncated` and the individual verdicts.
`issues` contains surviving or inconclusive mutations. A `verified` result
only covers the tested subset. `no_mutants` means no supported comparisons
were available. Full individual reports remain available through the
separate commands below.

For deterministic runners only, add a non-empty `cache_revision` to each
trusted check configuration that may be reused. Include absolute paths of
additional test scripts and inputs in `cache_dependencies`. Bump the revision
whenever external state or toolchain inputs change. The server fingerprints
the worktree, commit, symbol, depth, declared inputs, executable and absolute
file arguments. Unsupported dependency metadata disables reuse. Only successful
results are cached, up to 128 entries per process. Changes to ordinary tests
invalidate their mutation results independently of the external suite.
An entirely cached response includes both names under `cached` with
`executed: false`. Use a fresh process for a cold rerun.

For several files or functions, replace the single path and symbol with
`targets`. Use one worktree and up to eight distinct pairs. For example

~~~json
{"repo":"/work/app","targets":[{"path":"src/cart.ts","symbol":"total"},{"path":"src/tax.ts","symbol":"rate"}],"run":true}
~~~

The response preserves target order and reports individual errors. Inspect
each row when the batch status is `incomplete`. On a repeated request with
unchanged inputs, successful checks are reused. After a survivor, the local
control is repeated and only unresolved comparisons are retried.
`tested_mutants` and `reused_mutants` distinguish fresh execution from reuse.
Changing a test file invalidates all mutations that depend on that suite.
An independent suite with unchanged inputs can still be reused.

For sandboxed checks, keep a single process open for the editing session.
Use a private writable temporary directory and the two check configurations
for the original worktree, then start the following helper.

~~~sh
python3 scripts/verify_session.py --binary /absolute/cgrx \
  --repo /work/app --targets /private/targets.json
~~~

The targets file is the JSON array above. Send one line containing
`preview` or `run` per request and read one JSON line back. Closing stdin
stops Core and removes the private snapshot. The helper uses a local clone
of HEAD, synchronizes only declared inputs and rejects changes during a
check. Restart after committing, changing the target list or updating runner
configuration. Use the same sandbox permissions as for the check commands.

- `find_edge_cases` suggests inputs from comparison operators and source
  patterns for coercion, missing values, collections, time, copying and locks.
  The suggestions are heuristic. Review them against the intended contract.
- `verify_patch_independently` compares configured files at HEAD with their
  current contents in separate temporary directories. Set
  `CGRX_INDEPENDENT_CHECKS` using the same schema as `CGRX_QUALITY_CHECKS`.
  List the production inputs and use a separate operator-owned runner with
  fixed tests outside the editable checkout. Independence depends on that
  runner. A failing control followed by a passing candidate yields `verified`.
  Two passes yield `not_reproduced`. Two failures yield `still_failing`.
- `mutation_check` uses `CGRX_QUALITY_CHECKS` and runs the unmodified tests
  first, then tests up to four individual comparison changes in source order.
  Check `truncated` and review survivors for equivalent behavior or missing tests.
  A passing mutant is a survivor. A failed baseline prevents scoring.

Verification and mutation commands default to preview. Supply `run: true`
only with trusted checks. Configure runners to exit 0 for passing tests,
1 for assertion failures and another code for build or infrastructure errors.
Timeouts and other exit codes are inconclusive. The temporary directory
separates input files. Executable checks still run with the operator's OS permissions.

For sandboxed evaluation, put `CGRX_RESOURCE_DIR`, the Git metadata used
for managed indexing and build caches under writable temporary storage.
Verify a preview against the exact configured checkout before measuring.
Treat a JSON-RPC error such as `cgrx.resource_unavailable` as a failed
evaluation even when the transport process exits successfully. Check the
returned `executed` field before crediting any test run.

### Trusted checks

Set `CGRX_QUALITY_CHECKS` to a JSON object keyed by canonical root and
target file. Each check lists its complete input set and a fixed argument
vector starting with an absolute executable. For example:

~~~json
{"/work/app":{"src/cart.ts":{"files":["src/cart.ts","tests/cart.test.mjs"],
 "argv":["/usr/local/bin/node","--test","tests/cart.test.mjs"],"timeout_seconds":30}}}
~~~

Only `run:true` executes a check. Stage up to 32 regular UTF-8 files of at
most 2 MiB each, including the target. Each run uses a new private temporary
directory, cleared environment and a 1–120 second timeout per command.
The test runner must run on these copied files and exit nonzero on failures.
Timeout or input drift cannot verify a repair. Command output is withheld.
This isolates file copies, not OS permissions. Trusted programs and project
tests still run with the server user's filesystem and network access. Enable
only for trusted projects and clients. Never supply secrets or rely on this
as a sandbox for untrusted code.

## Predictive context and structural edits

For multi-step work in a managed worktree, pass `intelligence: true` to
`prepare_task_context`. The usual status and scope rules apply. Inspect
`definitions`, `file_blake3`, callers, dependencies and test evidence.
An exact lookup can populate up to twelve in-memory packets. A background
worker prepares up to two likely next symbols from graph neighbors and
nearby definitions, ranked with prior visits. Repeat the call with a predicted
symbol as the task and the same scope. The `context_cache` field reports
`miss`, `predicted` or `hit`. Prediction is best effort. Graph changes release
the packet cache. The normal freshness check runs before cache access.

Project Brain keeps up to 64 definition records under the graph state directory
in `.cgrx/project-brain-v1.json`. These contain names, paths, scope and file
hashes, test paths, related names and visit counts. No task text or source
bodies are stored there. Keep this metadata private. The `brain.symbols`
list is keyed by definition position. Changed file hashes, tests or links
reset the matching record. Missing or busy storage leaves graph results
available. `include_memory: false` disables the separate decision recall.
Omit `intelligence` to avoid recording graph metadata. Small token budgets
can omit the brain summary or predictions. Always inspect truncation.
For these two opt-in requests, the token-efficient multi-repo profile keeps
the canonical repository path, short revision and generation (`at`), working
tree digest and per-file hashes. It omits empty optional lists. Use the
full profile if you need the full revision and routing ID.

To preview an edit, send a task and an `edits` array to `prepare_edit_bundle`.
Use an exact current path, symbol and file digest from the definition.
For example, to replace both occurrences of a local identifier in one function:

~~~json
{
  "task": "Rename the local variable",
  "edits": [{
    "path": "src/cart.ts",
    "symbol": "total",
    "file_blake3": "<current 64-digit hex digest>",
    "kind": "identifier",
    "before": "subtotal",
    "after": "itemTotal",
    "count": 2
  }]
}
~~~

Up to 16 operations and 64 exact syntax nodes are allowed across files.
Supported node names are `identifier`, `string`, `number` and `call_expression`
where the file's grammar uses that name. Include delimiters for strings.
The engine parses verified files, selects whole nodes inside unique definitions,
checks overlap and expected counts, and parses the proposed result again.
Stale inputs or an insufficient output budget reject the whole batch.
The result includes before and after BLAKE3 hashes and descending, half-open
UTF-8 byte ranges for each file. No source is written.

Review the ranges, recheck the before hashes, apply authorized changes with
the client's editor and verify the resulting hashes and tests. Syntax matching
cannot establish binding identity, detect every shadowed variable, update
callers automatically or prove type safety. Use language tooling for those checks.
Run `CGRX_TEST_BINARY=target/release/cgrx python3 scripts/test_intelligence.py`
to check the stdio workflow.

When planning an edit, start with `prepare_change_plan`. For a known target
use `prepare_edit_bundle`. In task context, `reference_hints` are bounded
identifier matches in scoped indexed source, including possible comments and
unrelated names. Inspect them when callers are missing. They never prove a call.
Memory recall gives an additional ranking bonus to complete multi-word matches.

In multi-repository mode, `status` retries once if its graph worker disconnects.
The usage event records `cache=reopened` after recovery. Mutations are never
replayed. Reconcile uncertain memory writes by ID before trying again. A lost
worker reply can lack the ID. Recall the fact in the same scope and check its
version. If the result remains uncertain, stop and report it.

Use `cgrx usage-report --json --log-dir "$CGRX_LOG_DIR"` on local usage logs.
Compare per-tool latency with admission wait in microseconds and response bytes.
Admission measures waiting for a request permit. Partial batches include per-item
errors even when the RPC itself succeeded. Empty counts refer to recognized
primary arrays. Partial counts include explicit truncation and shortened definitions.
Use each counter's `observed` denominator. Missing fields in old logs are unknown.
Analysis cache hits are independent of repository routing hits.
For calls lasting at least 500 ms, `slow_calls.by_phase` counts admission,
index opening and reclamation when a measured phase accounts for at least
half the latency. Other calls fall into `memory_other` or `other`, including
older logs without detailed timings. Queue time before dispatch is excluded.

To measure a task, submit one explicit lifecycle event per invocation of
`cgrx usage-event --log ./cgrx-usage.jsonl`. Pass a JSON object on standard input.
Lifecycle events can share a JSONL file with tool calls.

~~~json
{"event":"task_lifecycle","task_id":"0123456789abcdef0123456789abcdef","sequence":0,"timestamp_ms":1730000000000,"kind":"start"}
~~~

Generate a fresh random 32-character lowercase hexadecimal ID per task.
Use consecutive sequence numbers starting at zero and millisecond timestamps from
the same clock. Record events when they happen.

- Use `start` first and `finish` at task completion.
- Use `phase` with a `phase` value of `context`, `coding`, `waiting`,
  `verification` or `untracked`. Each transition ends the previous phase.
  Time before the first transition and during `untracked` contributes only
  to total elapsed time.
- Use `attempt` once per completed attempt with a Boolean `success`. Supply
  `input_tokens` and `output_tokens` when measured for that attempt. These
  are per-attempt counts. Omit unknown counts.

Retry logging with the same sequence and fields. The report counts identical
replays once across all input files. Tasks with conflicting events, missing
sequences, timestamp regressions or missing boundaries count as incomplete and
contribute no timing, attempt or token totals. First-pass success uses the
first recorded attempt per completed task, and each token counter has its own
observed-attempt denominator. The writer accepts only the fields above. The
report contains aggregate metrics and omits the random task IDs. Legacy logs
retain their existing report fields.

CGRX ships the reusable `cgrx-code-discovery` skill instead of requiring a
large permanent block in `AGENTS.md`. Install or update it with:

~~~sh
cgrx skill install
~~~

The skill uses OpenAI's progressive-disclosure layout: a concise trigger in
`SKILL.md`, detailed change-verification and budgeted-context references, and
`agents/openai.yaml` metadata declaring the registered `cgrx` MCP dependency.
Its source is under
`crates/cgrx-cli/assets/cgrx-code-discovery` and is embedded in the executable,
so the installed workflow always matches that CGRX build.
The layout follows the
[official OpenAI skill documentation](https://developers.openai.com/codex/skills).

The command writes to `$HOME/.agents/skills/cgrx-code-discovery`. It also
migrates the earlier marked `cgrx-agent` block out of
`$HOME/.codex/AGENTS.md`, preserving all unrelated rules and saving the
pre-migration file as `AGENTS.md.cgrx-backup`.

### Optional local skill catalog

Use an explicit local JSON manifest to search a collection without placing its
skill list in every prompt. Keep the existing packages as the source of the
instructions. Point each entry at an approved local package directory.

~~~json
{
  "skills": [
    {
      "id": "vitest",
      "description": "Write and run targeted Vitest tests",
      "aliases": ["тесты компонентов", "frontend unit tests"],
      "root": "/absolute/skills/vitest"
    }
  ]
}
~~~

Set an entry's optional `repo` to an exact canonical worktree root to expose
it only in that worktree. A worktree entry takes precedence over a global entry
of the same ID. Search returns up to three candidates ranked by name, aliases
and description. Use the ID and version of the chosen candidate to read it.

~~~sh
cgrx skill search --catalog /absolute/catalog.json --repo /absolute/worktree --query 'тесты компонентов'
cgrx skill load --catalog /absolute/catalog.json --repo /absolute/worktree --id vitest --version VERSION
~~~

Read the response's `text` field. When the main instructions request a reference,
pass its package-relative Markdown path with `--file references/example.md`.
The version checks the selected `SKILL.md` and package scope. The returned
`file_digest` identifies the bytes of a reference independently. Search again
if the selected skill changed. The CLI uses the explicitly configured manifest,
reads bounded text files and never runs scripts or fetches packages.

Use `resolve` to search and load matching main instructions in one call.
Pass a JSON array with up to eight independent requests. Each request carries
its own worktree root and a unique response key.

~~~sh
cgrx skill resolve --catalog /absolute/catalog.json --requests '[
  {"key":"frontend","repo":"/work/frontend","query":"Vitest regression tests"},
  {"key":"backend","repo":"/work/backend","query":"Go table-driven unit tests"}
]'
~~~

A `resolved` result points to a zero-based index in `documents`. Two requests
for the same scoped package and section set share one document. Weak or close matches return
`needs_selection` with versioned candidates. Choose a candidate and pass its
ID and version to `load`. Other requests still complete after an individual
`no_match` or `error`. The combined document payload is capped at 128 KiB.

Set `sections` on a resolve request or pass `--sections '["Run and interpret"]'`
to `load` to read only specific `SKILL.md` sections. Use the exact title of
a heading written with `#` markers. Each selected section includes its
subsections. The result also keeps frontmatter and the introduction. Use
`[]` for just the heading list. Omit the option for the full file.
Unknown or duplicate headings produce an error. For ambiguous skill matches,
pass the same section selection when loading the chosen candidate.
Check the full instructions when needed to satisfy required steps outside
the selected sections. The version and file digest still identify the complete
source file.

The CLI can coexist with normal Codex skills. Removing the native catalog from
the initial prompt requires a separate client setting and a discovery rule.
Compare actual model usage before changing that setting. The bytes returned
by the local CLI do not establish the model's prompt-cache hit rate.

For approved isolated Codex evaluations, `scripts/skill_eval_usage.py`
wraps the existing skill evaluator and receives response token counts on a
temporary loopback OpenTelemetry endpoint. It saves input, cached input,
uncached input and output tokens per completed model response. It checks the
sums against the CLI turn totals and marks missing telemetry as incomplete.
The wrapper does not edit Codex configuration and does not save raw telemetry
or tool bodies. Redirect its JSON output to a private file.

~~~sh
python3 scripts/skill_eval_usage.py --runner /absolute/bin/codex-skill-eval \
  --key RECORD_ID-BASELINE_SHA256 --prompt /absolute/tasks.txt \
  --cache-label benchmark-cohort
~~~

For a first-seen and repeat comparison, use a fresh cohort label and run again
with the same label and prompt. The provider can already have a cached common
prefix. Use actual cached counts when describing the first run, and keep the
same model, tool configuration and task list for the repeat.

Use `--inspect-startup --tokenizer /absolute/cgrx` with the same prompt and
cache label to count the visible startup blocks without running the model.
The report groups tool schemas, agent instructions, environment instructions,
project context and the task. These are local tokenizer estimates. Use the first
model response for the actual billed-input measure.

For an isolated CGRX workflow trial, add `--compact-start` to inspection and
evaluation. This uses the tested Codex capability to omit the startup summaries
of tool namespaces. Tool schemas and project instructions are preserved.
CGRX skill selection still goes through the local catalog. Use the startup
digests to verify the retained blocks and the evaluation results to check
selection quality. The flag is experimental in the tested Codex build and
applies only to the invoked process.

### Defer project procedures

`cgrx rules startup` produces an opt-in startup view of a worktree's root
`AGENTS.md`. It keeps all unlisted text verbatim. Each reviewed route replaces
one named Markdown section with an explicit instruction on when to load it.
Keep authority limits, approval rules and always-applicable instructions in
the startup view. Defer detailed procedures used only for particular tasks.

~~~json
{
  "projects": [
    {
      "repo": "/absolute/worktree",
      "sha256": "SHA256_OF_THE_ORIGINAL_AGENTS_MD",
      "routes": [
        {
          "id": "test-setup",
          "heading": "Installing test dependencies",
          "before": "Load the full procedure before installing test dependencies."
        }
      ]
    }
  ]
}
~~~

~~~sh
cgrx rules startup --manifest /absolute/rules.json --repo /absolute/worktree
cgrx rules read --manifest /absolute/rules.json --repo /absolute/worktree --id test-setup
~~~

Use the `text` field from either command. Read the routed text before the
named action. If a route fails or the source digest changes, read the full
rules file and review the manifest before using a shortened view again.
Nested rules and global Codex instructions retain their normal discovery
requirements. Both commands are read-only and refuse a root override.
They do not change Codex's automatic instructions or replace any file.

### Global rules and automatic skill selection

Use the reserved manifest entry `"repo": "@global"` to pin the digest of
`~/.codex/AGENTS.md`. The same startup and read commands accept
`--repo @global`. Keep authorization, isolation, source precedence, and
verification gates available at startup. The generated view is for clients
that can supply their own startup text. Codex loads its home instructions
independently. Generating this view does not change the live home.

From the CGRX checkout, build a private index for each trusted worktree.
Use absolute paths to the binary and indexes when invoking from elsewhere.

~~~sh
python3 scripts/cgrx_context.py --binary target/release/cgrx index \
  --repo /work/app --output /private/app.json
python3 scripts/cgrx_context.py --binary target/release/cgrx prepare \
  --index /private/app.json < /private/requests.json
~~~

Indexing uses the enabled, file-backed Codex catalog from `debug prompt-input`.
Optional `--aliases` takes a skill manifest to supplement matching. Run
`index --watch` to refresh every minute, or rerun after package changes.
The index reuses vectors for unchanged files and drops disabled entries.
When the local multilingual E5 model is absent, indexing uses lexical search.
Reindex after a model change. Keep index files and route policies private.

The request is an array of up to eight objects containing `key`, `repo`,
and `query`. Pass additional `--index` arguments for other worktrees.
`prepare --serve` accepts one array per line and retains the E5 worker.
Close stdin to stop it. Selection combines semantic similarity, lexical
matches and bilingual intent hints. Inspect `needs_selection` when scores
are close. Selected sections are excerpts. Consult the complete skill for
workflow requirements that extend beyond the excerpt.

Use `prepare --rules /private/routes.json` to include relevant rules directly
in the response. A matching skill ID or a lowercase task word loads the exact
reviewed section. Explicit startup gates still apply on a missed trigger.

~~~json
{
  "manifest": "/private/rules.json",
  "routes": [
    {"repo":"/work/app","id":"test-setup","skills":["vitest"],"terms":["test"]},
    {"repo":"@global","id":"delivery","terms":["release","deploy","релиз"]}
  ]
}
~~~

### Deltas for repeated tool reads

On the multi-repository MCP server send `_meta` alongside the tool name and
arguments in `tools/call`, for example `{"cgrx/delta":{"scope":"task-1"}}`.
Store the returned `full` object and `receipt` together. After consuming it,
send the receipt back as `previous` inside `cgrx/delta`. Each call runs the
normal tool and freshness checks. Repeated results return `changed` and
`removed` for top-level fields. Apply removals and then changes. A new
`full` replaces the previous snapshot. Use `"fields":true` for per-field
comparisons on large changing objects. This increases receipt size.

Drop receipts after truncation, lost state or a change of task. Keep scope,
tool arguments and workspace stable. Memory tools, actions and existing
delta tools keep their original response. Treat unwrapped errors and mixed
media as ordinary responses. For other structured outputs the standalone
`scripts/cgrx_context.py delta --repo /work/app --tool NAME --scope TASK`
filter accepts JSON with `arguments`, `result`, and optional `previous`.
Its receipts are specific to that filter.

## Patch-impact evidence

Start the MCP server with `--toolset full` to use these patch-impact tools.

`scan_risks` compares the working tree with HEAD. An informational
`CHANGED_CALLEE_IMPACT` is a candidate for review, not a confirmed bug.
`caller` and `changed_target` identify the actual endpoint paths/symbols.
`base_edge` is historical proof; `current_edge` is one definitive live CALLS
proof for that exact current endpoint pair, with its repository-relative path,
byte span, source hash, resolver and relation confidence. Its span locates the
callsite, unlike `caller.span`, which locates the caller's definition name.
Interpret current evidence with the response `snapshot`, and baseline evidence
with `base_revision`. A proven relation does not prove a defect. Multiple
callsites for a pair are not exhaustively listed. Existing scan/result/source
budgets, `partial` and coverage gaps still apply; absent impacts are not
whole-program coverage or evidence of correctness.

`changed_paths` is the indexed graph delta, not every path reported by Git.
`scan_risks` also reports `unindexed_changed_paths` and its full count when a
working-tree path has no graph hash (for example, an unsupported C++ or Swift
source). Such paths produce `UNINDEXED_CHANGED_PATH` gaps and `partial=true`;
inspect them directly rather than treating an empty finding list as a pass.
These paths are live Git observations, not snapshot-bound graph evidence. The
structured path list is bounded to 20 (12 in the compact MCP response); use
the count to detect truncation.

## Incoming call chains

When the target symbol and its defining file are known, run `status`, then
call `find_usages` directly with `symbol`, repository-relative `path`,
`scope.relation_kinds: ["CALLS"]` and the required `depth`. Match
`source_ref` and `via_ref` in the compact rows to assemble the incoming
chains. Check index coverage for the files used as evidence. Read the source
when coverage is partial or an edge needs verification.

Use `search_graph` to resolve an unknown or ambiguous definition. Use
`trace_path` to find reachable symbols by hop. For example, when two handlers
reach the same storage function through separate services, the usage edges
identify which handler calls each service.

## Shorter navigation responses

Set `brief: true` on a navigation call when the task needs less context:

- `status` keeps revision, freshness, running-server identity and coverage.
  It omits refresh timing and process resource diagnostics.
- `search_graph` may return a `path_id` column and a `paths` array when
  indexing repeated paths reduces the response. Resolve `path_id` as a
  zero-based index into `paths`. Symbol references, spans and paging stay
  available. If indexing would increase the response, the `path` column stays.

These options affect the compact result. The `full` profile still includes
the complete structured result.

## Small agent A/B protocol

Use a fixed task set with independently specified acceptance tests and expected
source evidence. Pin repository revision/patch, model, prompt, tool versions,
budget and cache policy. Run A (ordinary source discovery) and B (CGRX discovery
plus required source fallback) in separate clean copies. Alternate run order and
repeat paired tasks; keep failed/incomplete runs in the report.

Record **end-task correctness** first: acceptance-test results, source-supported
claims, false positives, missed expected impacts and completion status. Report
**whole-task token totals** for each arm from start through final verification,
including all model turns, tool results and retries; distinguish input, output
and cached tokens using the same accounting source. Mark unavailable counts
unknown, not zero. Compare paired totals only alongside correctness, with run
count and spread, not a token-savings claim from a single successful task.

Keep tool microbenchmarks separate: per-call latency, serialized response bytes,
warm/cold index state and repetitions diagnose tool costs. They do not measure
agent task correctness or total tokens. This protocol is a proposed experiment,
not measured A/B results.

## Change verification plan (development)

`scan_risks(repo, mode="changes", limit=20)` now includes `verification_plan`.
It is a read-only checklist, not a test runner:

- `review_findings` and `review_impacts` are zero-based references into the
  response arrays: inspect those candidates and their evidence first.
- `related_tests` contains **test candidates** selected by conventional symbol
  or file names, connected by one or two current, proven CALLS edges to a
  returned changed-callee impact. `impact_index` identifies the changed target;
  `call_chain` runs from the candidate toward it. Each proof has a current
  source hash and callsite span. This is structural dependency, not proof that
  a test asserts the changed behavior or is discovered by a runner.
- `test_reach` is a per-impact summary that improves on a yes/no reach flag.
  `candidate_paths_found` means at least one convention-selected candidate has
  a current, source-verified one- or two-edge CALLS path. The referenced tests
  carry `reach.status=proven_call_path` and exact depth. Test identity remains
  `convention_candidate`, `behavioral_coverage` remains `unknown`, and
  `execution_status` remains `not_run`. `no_candidate_in_bounded_graph` is an
  abstention within the two-edge budget, not evidence that no relevant test
  exists.
- All selected endpoints are checked against indexed file hashes. Stale source,
  material parser/stale/exclusion gaps and exhausted source budgets suppress
  affected candidates. An unrelated dynamic-dispatch gap keeps the plan partial
  but does not erase an independently proven positive CALLS edge.
- `execution_status="not_run"` means **no test was executed**. Confirm candidate
  identity, inspect its assertions and use the repository's test instructions.
  The tool deliberately does not guess commands, workspace packages or flags.
- Recorded runs are opt-in execution evidence: build a `TestRunRecord` with
  the literal `runner_command`, the exact 40-hex `revision` the runner
  executed against, and per-test `results` (`path`, `symbol`, `passed` /
  `failed`, plus the `source_hash` copied from the scanned `related_tests`
  entry). Pass it to `scan_risks_with_test_runs`. A result annotates a
  candidate only on exact revision match **and** exact file-hash match; a
  fresh `failed` wins over `passed` so failures are never masked. Anything
  stale or mismatched keeps `not_run`, exactly as a scan without runs.
  Annotated candidates carry `execution_status="passed"|"failed"` and an
  `execution` object (`runner_command`, `revision`, `status`); the top-level
  `execution_status` becomes `passed`, `failed` or `partial` (only some
  candidates covered). `test_reach` entries are annotated per impact the same
  way. Refresh the scan after further edits — recorded hashes go stale.
- `partial` inherits scan uncertainty; `truncated` specifically reports the
  test-candidate output cap. Each result array is bounded by `limit`; the two
  arrays do not share one combined cap. See top-level `coverage_gaps` and counts.
- `complete_test_suite=false` always. `no_candidates_in_bounded_graph` does not
  mean no tests exist. Selection starts from returned baseline-backed impacts:
  newly added/removed symbols, paths beyond two calls, unsupported framework
  callbacks, Rust attributes without naming hints and unresolved imports may
  require manual discovery. `review_changed_paths` reminds the agent to inspect
  the changed-path list independently of graph findings.

Reusable agent instruction:

~~~text
After editing, call scan_risks with the same canonical repo and a small limit.
Inspect review_findings and review_impacts using their response-array indices.
For related_tests, verify candidate identity and assertions, then choose test
commands from repository instructions. Record actual command results separately;
never translate not_run into passed. Read changed paths and coverage gaps even
when related_tests is empty. Refresh after further edits; do not reuse old spans.
~~~

This first slice has bounded regression/MCP tests, not a measured improvement
in end-task agent accuracy or total token consumption.

Positive impact evidence is independent of unrelated unresolved calls in the
same file: those gaps keep `partial=true`, but do not erase an existing proven
CALLS relationship. Both caller and changed-target source hashes are checked
before emitting an impact. Parser/stale/exclusion gaps still suppress affected
impacts. Removed-target findings remain stricter: any relevant baseline/current
coverage gap prevents an absence-based candidate.
