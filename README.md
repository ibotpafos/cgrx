# CGRX

[![CI](https://github.com/ibotpafos/cgrx/actions/workflows/ci.yml/badge.svg)](https://github.com/ibotpafos/cgrx/actions/workflows/ci.yml)
[![PHP validation](https://github.com/ibotpafos/cgrx/actions/workflows/php-validation.yml/badge.svg)](https://github.com/ibotpafos/cgrx/actions/workflows/php-validation.yml)

**Local, evidence-oriented code intelligence for AI coding agents.**

One Rust executable. One stdio MCP server. Multiple Git repositories selected
explicitly on each request. No embedding service, hosted index or API key.

[Русская инструкция](docs/installation.md) ·
[Project commands and semantic edits](docs/project-commands.md) ·
[Task execution and recovery](docs/code-mode.md#task-execution-and-recovery) ·
[Native edits](docs/native-edit.md) ·
[Indexing and worktree caches](docs/continuous-indexing.md) ·
[Git analysis](docs/git-intelligence.md) ·
[Project health](docs/project-doctor.md) ·
[Shared research cache](docs/research-cache.md) ·
[Smart Context](docs/smart-context.md) ·
[Review coverage](docs/review-coverage.md) ·
[Language servers and local assistance](docs/code-assist.md) ·
[Performance measurements](docs/performance.md) ·
[Releases](https://github.com/ibotpafos/cgrx/releases) ·
[Agent skill](docs/agent-usage.md) · [Local screenshot checks](docs/ui-observation.md) · [Contributing](CONTRIBUTING.md)

For multiple local MCP clients, see [sharing warm graphs](docs/daemon.md).
CGRX defaults to **[Native Code Mode](docs/code-mode.md)** — a compact 3-tool stateful
JavaScript REPL embedded in the Rust binary (~400 schema tokens upfront vs ~6,000+ in
classic mode). Pass `--mode classic` (or `CGRX_MCP_MODE=classic`) for the legacy
individual tool surface.

## Features

- Symbol and structural-pattern search, exact source definitions and bounded caller/callee traces.
- Task-sized context with token budgets, follow-up retrieval handles and reusable
  BM25 document terms with source fingerprints and scope-specific ranking.
- Persistent [agent memory](docs/decision-memory.md): facts, episodes, procedures
  and task checkpoints, with local multilingual search, source freshness and
  versioned corrections.
- Coverage reporting: unresolved relationships remain unknown, not absent.
- Candidate relationship-risk detection for working-tree changes.
- Deterministic change missions that group impacts, order conflicting work and
  expose safe parallel batches to coding agents without a model.
- Snapshot-bound similar functions with call evidence and coverage.
- Snapshot-bound architecture projection with packages, proven boundaries,
  hotspots, package cycles and deterministic weighted communities.
- Incremental working-tree refresh, isolated repo identities and writer locks.
- Source graph packs: Rust, Go, Java, TypeScript/TSX, Python, C, C++, Kotlin and Swift.
  Resolution depth varies by language; this does not replace a compiler or language server.
- C++ indexes `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx` and C++ syntax in `.h`.
  Valid C headers retain the C parser. Classes, namespaces and callable definitions
  are discoverable; unknown member dispatch and ambiguous bindings remain coverage gaps.
  Proven calls are limited to unique same-file free functions with known primitive
  arguments. Templates, unknown receivers, macros and imported overloads abstain.
  Untracked discovery is bounded to 8192 filesystem entries and reports truncation.
- Swift is enabled by default for `.swift` files, including nominal types,
  protocols, extensions, properties and callable declarations. Source selectors
  distinguish repeated names and overloads. Calls and type references use exact
  same-file declaration proofs. Broad member proofs require a file-private type;
  visible types retain only zero-argument Void statement calls. Dynamic dispatch,
  imported bindings, open nominal type scopes and ambiguous
  overloads remain explicit coverage gaps. The legacy `experimental-swift` feature
  is accepted for compatibility and no longer changes the registry.
  Optional [Swift compiler evidence](#swift-compiler-evidence) adds source-bound
  cross-file calls and references for the selected build configuration.
- PHP validation is available behind the explicit `experimental-php` build feature and stays
  outside the production language contract until its reviewed evidence is promoted.
- JavaScript (`.js`, `.mjs`, `.cjs`) is available in source builds with
  `--features experimental-javascript`. It proves bounded lexical calls and relative
  ESM/CommonJS callable bindings; dynamic receivers and unsupported imports retain
  coverage gaps. [Validation and limits](docs/benchmarks/javascript-evidence-2026-10-07.md).

## Roadmap

See [Competitive positioning](docs/COMPETITIVE.md) for the full comparison and
roadmap. The four phases toward competitive parity are:

- **P1 — Language breadth:** grow from the current 9 source graph packs (Rust, Go, Java,
  TypeScript/TSX, Python, C, C++, Kotlin, Swift) toward 10+ languages with conservative relationship
  proofs (`crates/cgrx-languages/src/`).
- **P2 — Monorepo scale:** replace hard caps (e.g. `100_000`/`20_000` in
  `crates/cgrx-cli/src/runtime/risks.rs`) with streaming, pagination and
  configurable limits.
- **P3 — Team / shared index server:** move from repo-scoped runtimes to a shared
  index, starting with per-project resident-cost measurement.
- **P4 — Safe model-free apply:** let agents execute the deterministic
  `suggest_refactors` / `scan_risks` handoffs without an LLM, refusing any edit
  that crosses a `blocked_by_gaps` boundary.

## Install with one command

~~~sh
curl -fsSL https://raw.githubusercontent.com/ibotpafos/cgrx/v0.1.0-alpha.31/install.sh | sh
~~~

Installs to `$HOME/.local/bin/cgrx`, without sudo. Apple Silicon macOS downloads
and verifies the release archive; Linux and Intel macOS build the pinned tag
(requires rustup with Rust 1.89.0, Git and a C compiler). Existing binaries are
backed up before replacement. MCP initialization is checked before activation.
Client configurations and shell profiles are left unchanged.

Install the reusable agent workflow once:

~~~sh
"$HOME/.local/bin/cgrx" skill install
~~~

This writes the `cgrx-code-discovery` skill to
`$HOME/.agents/skills`. If an older managed CGRX instruction block exists in
`$HOME/.codex/AGENTS.md`, the command backs up that file and removes only that
block. Codex discovers the skill automatically; restart it only if the skill
does not appear.

Override the destination with `CGRX_INSTALL_DIR=/absolute/path` on the `sh` side
of the pipeline; use `sh -s -- --source` to force a source build.

## Install from source

Prerequisites: Git, Rust **1.89.0**, and a C compiler for Tree-sitter.
The alpha uses Unix APIs: macOS is locally verified; Linux is covered by CI.
Native Windows is not supported.

~~~sh
git clone https://github.com/ibotpafos/cgrx.git
cd cgrx
git checkout v0.1.0-alpha.31
cargo install --locked --path crates/cgrx-cli
~~~

The default executable path is $HOME/.cargo/bin/cgrx. Cargo downloads dependencies
during installation. Graph queries run locally; semantic memory downloads its
embedding model on first use. Set `CGRX_MEMORY_EMBEDDINGS=off` for memory without
that download; see [agent memory](docs/decision-memory.md) for cache configuration.
A macOS Apple Silicon binary with SHA-256 checksums is available on the release page.

## Connect once, query many repositories

OpenAI Codex CLI:

~~~sh
codex mcp add cgrx -- "$HOME/.local/bin/cgrx" serve --multi-repo --response-profile token-efficient
~~~

Restart the MCP client after configuration changes. Every tool request must
include the absolute Git worktree root in **repo**. Example status arguments:

~~~json
{"repo": "/absolute/path/to/repository", "paths_or_scope": ["src"]}
~~~

CGRX writes its managed index under Git metadata, not into source files.
For Git indexes between 64 KiB and 64 MiB, repeated checks can reuse Git's
untracked-directory cache in a temporary private index. Each refresh runs
`git status` and checks the original index for changes. The copy is local to
one runtime and is removed when it closes normally. The normal read-only
check remains available for alternate Git environments, split indexes,
worktrees with `.gitmodules` and unavailable temporary storage. No Git
configuration changes are needed.
On repeated checks CGRX reuses the expanded TypeScript import paths for
up to 131,072 candidates with at most 16 MiB of path text. It checks files,
parent directories and configuration again on disk. An unchanged directory
can confirm several missing names at once. For files used only to resolve
imports, matching file identity, size, timestamps and indexed hash avoid
repeated reads. A newly created
ignored module can affect resolution without becoming a searchable source
until Git reports it as tracked or untracked.

The first graph edit after opening an index rebuilds native relations.
On later edits to existing TypeScript and TSX files, CGRX replaces text
and source hashes in place when extracted bindings, spans and graph metadata
match. Structural edits recompute relations for changed sources, direct
importers, re-export chains, possible name matches and non-TypeScript
sources with global lookup. CGRX reuses reverse imports, alias mappings
and path spelling checks while the module paths, configuration and file
inventory remain valid. It checks export identities again and rebuilds
the query indexes.
New or deleted sources, changes to resolution inputs, parser errors and
ambient module changes use the full rebuild. No MCP setting is required.

Managed MCP serving also supports Git repositories before their first commit:
an explicit `unborn` revision represents an empty committed baseline while the
graph reads current worktree files. Risk scans report `NO_COMMITTED_BASELINE`
and remain partial. Creating the first commit refreshes the baseline automatically.
Untracked directories share a lazy scan in turns, so a generated directory
cannot consume every entry before sibling sources are considered. The scan
reads at most 8192 entries and keeps at most 32 directory iterators open,
deferring additional directories until a slot is free. Exhausting the budget
remains an explicit coverage gap; the bounded prefix follows filesystem order.
See [installation](docs/installation.md) for OpenCode, binary installation,
updates, uninstalling and troubleshooting.

For examples from the current project, call `find_implementation_examples`
with `{"task":"buildPreviewUrl"}` or a short description of the behavior.
An exact function name selects an anchor. Use `paths` to disambiguate it
and restrict results. The tool compares up to 48 candidates with the same
extension using normalized token sequences, names and shared callees.
It returns up to three other implementations under `definitions`, with
source, ranking evidence in `basis`, callers, dependencies and test hints.
Descriptions use task search. The usual task budget and memory options apply.
Test files are excluded from implementation results.

To review local changes call `review_change` with `{}` or
`{"base":"HEAD~1","limit":10}`. The default base is HEAD and the default
section limit is 20 (1–50). In multi-repository mode include `repo` in
both calls. The review lists affected consumers and tests, retained calls
to removed targets, declaration changes, matching normalized bodies and
reciprocal calls between functions in different files. These are review
candidates. A reciprocal call can predate the change. A missing test hint
does not prove missing coverage. For up to three files without graph or
filename hints, review also looks for literal paths in tracked test files.
Check `partial`, `coverage_gaps` and `truncated` before drawing conclusions.
Neither tool edits code or runs tests.

Call `generate_test_plan` with the same arguments as `review_change`.
It suggests regression cases for changed definitions and callers,
including boundary inputs inferred from source patterns. Check `tests`
for related files and `needs_test_search` for paths lacking test hints.
The `status` field describes the check preview. Without `CGRX_VALIDATION`
it reads `unconfigured` and cases are still available. Inspect `partial`
and `truncated` before relying on the list. No commands from the validation
configuration run, and the tool rejects `run`.

For read-only editing context in standard or full MCP, call
`prepare_edit_bundle` with `{"task":"refreshSession"}`. Optional `paths`
restrict graph results. Each verified definition includes a one-based line,
the file's BLAKE3 digest and a half-open UTF-8 byte range matching the
returned source. Recheck the digest before patching. A partial definition
only covers the displayed prefix. Skip unverified ranges. Declarations and
nearby examples are file-local hints, not resolved dependencies.

For a compiler error or stack trace, call `diagnose_failure` with
`{"log":"src/session.ts(14,3): error TS2322"}`. Supply sanitized logs up to
65,536 characters. The first indexed location in `path:line` or
`path(line,column)` format anchors the search. Use repository-relative or
absolute paths without spaces. A hint is a hypothesis. A changed file
does not establish causality. An unresolved location returns no definitions.
Only the selected symbol is used for project memory lookup.

Call `prepare_fix` with the same sanitized log to get `fix.options` and
`fix.verify` for a verified location. Suggestions use diagnostic codes
and can be generic for unknown errors. Confirm the failure still reproduces
before editing. When space allows, `fix.history` lists up to three commits
from the last eight touching the file. A `fix_hint` means the subject
suggests a fix or revert. Unresolved locations yield no suggested edits.

These three tools take `budget` (512–8000 tokens, default 2000) and
`include_memory` (default true). Supply `repo` in multi-repository mode.

For an ordered change plan in the standard or full toolset, call
`prepare_change_plan` with the same arguments as `prepare_task_context`.
For example, try `{"task":"Handle expired sessions in refreshSession","paths":["src/**","tests/**"]}`.
In multi-repository mode also supply the absolute worktree root as `repo`.
Use `include_memory:false` to skip project memory. Paths constrain graph
evidence only. The default response budget is 2,000 tokens (512–8,000).

Review the ranked `candidates` before editing. Each has a source preview
and ordered `steps`. Inspect dependencies and compare uses of the same
callee, then change the candidate only if it matches the task. Review
callers and selected second-hop callers via the named intermediate symbol.
`run_test` identifies a graph-linked test. Confirm `inspect_import_hint`
and `inspect_test_hint` matches before relying on them. A shared import name
alone does not prove a call. A filename hint can also come from a caller
or importing module. Add a regression test if coverage is missing.
No changes or tests are executed. This is a bounded static plan and can
miss dynamic calls. Narrow the task or supply an identifier for `no_match`.
If `truncated` is true, use the symbol reference to fetch more source or
increase the budget for additional steps.

For a first pass on a task, call `prepare_task_context` in the standard or full
toolset. For example, in multi-repo mode use
`{"repo":"/absolute/repo","task":"Change parse_header","paths":["src/**","tests/**"]}`.
Omit `repo` in single-repo mode. Include symbol names for precise matches.
For prose, use terms from code names and paths. For example, try
`{"task":"Счётчик непрочитанных уведомлений","include_memory":true}`.
The code search adds English aliases for a limited set of Russian development
terms. Project memory receives the original query. Include identifiers for
unfamiliar vocabulary and add a path for a common name such as `handleGet`.

The first description search builds an in-memory term index for names, paths
and the first 16 KiB of each definition body. Later queries reuse it until
the graph changes. Exact symbol lookups skip this step. No reindex command
or download is needed for term matching.

With the multilingual E5 model already in the [local cache](docs/decision-memory.md),
descriptions of three or more identifier tokens also use semantic search.
For example, try `{"task":"Как восстановить доступ, если забыл пароль?"}`.
Search combines the original term ranking, E5 vocabulary expansion, verified
graph neighbors and similarity to short summaries of up to 32 initial candidates.
The first successful E5 task starts a background pass over the project's
non-test syntax definitions with a parenthesis or arrow in their source.
While it runs, requests keep using the initial candidates. Once ready, searches
with more than 32 definitions in scope also rank the ten closest indexed
matches within `paths`. E5 also matches words in multilingual descriptions
against up to 2,048 frequent English identifier terms from the project.
Names matching multiple terms receive a ranking boost. For example, try
`{"task":"Где рассчитывают расстояние до спутника"}` in a project with
satellite and distance functions. Narrow the paths or name a symbol to
disambiguate. Project memory still receives your original description.

`vector_index.phase` reports `idle`, `building`, `ready` or `unavailable`.
Check `terms` for the project vocabulary size, `ready` and `total` for
definition counts, `computed` for new unique function
summaries, `reused` for definitions served from the previous cache and
`elapsed_ms` for the duration of a completed pass. A graph change drops old
node bindings and schedules a fresh pass. Equal summaries share one vector
even when line numbers change. Summaries use the symbol, filename and selected
words from the first 480 characters of code. Later edits outside that summary
can leave the vector unchanged.

After a completed pass, CGRX saves up to 150,000 distinct summaries and terms as
hashes and E5 vectors in `function-vectors-v1.bin` under the repository's
state directory (normally `.git/cgrx/managed`). Treat this file as private
project data. It contains no source text or queries. On restart the first
E5 task rebuilds node bindings from the current graph and reuses matching
vectors. Check `vector_index.persisted` after the pass to see whether the
cache was saved or restored. A changed model revision, invalid checksum or
missing file triggers fresh inference. With a read-only directory or above
the size limit, search still works in memory. A cold build can take minutes.
To discard the cache, stop the server and delete that file.

The `semantic` field reports `exact` for direct identifier matches, `e5` for
hybrid ranking, `lexical` for term-only search and `unavailable` when inference
fails and term results are retained. In addition to the function index,
the graph caches up to 1,024 query and candidate vectors in memory.
Use `CGRX_MEMORY_EMBEDDINGS=off` to disable E5 for both code and memory.
`include_memory:false` skips project notes while keeping local code search.
Optional `paths` restrict graph results (up to 32 patterns). Leave them out
to include callers and tests anywhere in the repository.

One graph refresh provides up to three definitions with source, direct callers,
dependencies and linked tests. A row's `definition` indexes `definitions` from
zero. Incoming links include a code excerpt when available. `test_hints` are
heuristics based on symbols or matching test filenames. File-only hints
have a path and definition index. No tests are run. In parallel the server recalls up to three
project memories, independent of path filters. Set `include_memory:false` to skip
recall. If recall fails, `memory_status` is `unavailable` and code still returns.
The context payload defaults to 2,000 tokens (`budget` range 512–8,000)
including routing metadata. Look for `truncated` and individual `partial` flags
and use `get_code_snippet` for more source.

The MCP server defaults to `token-efficient`, which returns the compact result
as both text and `structuredContent` for client compatibility. Use
`--response-profile structured-only` for clients that read `structuredContent`
to receive the compact result once. Use `--response-profile full` or
`CGRX_RESPONSE_PROFILE=full` for programmatic clients that need every internal
field. `orient` accepts `quick`, `standard`, and `deep` budget presets; when its
budget is omitted, CGRX chooses a 400-1000 token first-pass budget from the mode,
task, and scope. `orient` needs only `task`: its default mode is `BOUNDED`, with
`CALLS` at depth 1. Prefer a narrow scope, supplied as a path, paths or a partial
scope object. An explicit `budget` takes precedence over `budget_preset`.

For same-file TypeScript class calls, use
`cgrx index --root . --state /path/to/state --compiler-calls src/app.ts --json`.
See [compiler evidence](docs/project-doctor.md#publishing-typescript-calls)
for supported receivers and how to inspect candidates.

Compiler-backed method resolution is available through a SCIP index. For Rust,
generate it with rust-analyzer and pass it when the managed MCP server starts:

~~~sh
rust-analyzer scip .
cgrx serve --root . --scip index.scip
~~~

For an explicit index destination, use `cgrx index --root . --state /path/to/state
--scip /path/to/index.scip --json`. CGRX matches SCIP definition and reference
ranges to the exact called name before adding `SCIP_CONFIRMED` call edges.
References in receivers, type arguments, and callback arguments cannot resolve
the enclosing call. Only one global identity mapped to one concrete indexed
definition closes the gap; unknown or local alternatives preserve ambiguity.
Trait, abstract, protocol, specification, and pure-virtual method targets remain
visible as `DYNAMIC_DISPATCH` because their runtime implementation is still open.

Generate SCIP from the same source revision you index. Embedded document text,
when supplied by the indexer, must match the source; SCIP also permits omitted
text. Both the SCIP bytes and the import policy are part of the graph generation.
An obsolete semantic policy requires reindexing; a managed server rebuilds from
its source and supplied SCIP index. Without SCIP it rebuilds native evidence.
During live serving, a new Git HEAD withdraws the previous SCIP proofs. A
different SCIP artifact restores them once the indexed working sources match
committed HEAD. Publish the new file atomically after generating it for that
revision; rewriting identical bytes does not establish freshness. Missing or
incomplete files return typed errors until publication finishes. An omitted-text
artifact carries no source attestation, so its producer must ensure that its
references describe the current source, including the first explicit import.

### MCP memory lifecycle

`serve --multi-repo` keeps one repository by default. After 180 seconds without
a tool call to a repository, it drops that runtime and its continuation state.
Semantic embeddings run in a private native child, reused throughout one tool
call and reaped after that call, including durable-write verification. Its model
and inference allocations do not accumulate across chat processes. The same E5
model, vectors and persistent memory format are used. The MCP connection stays
open; the next tool call reloads the graph and
persistent memory. `ping`, initialization and tool-list discovery do not renew
repository activity. A running request is never stopped by the idle timer.

The default **post-request retention** budget follows macOS physical footprint
(including compressed memory) or Linux RSS plus swap. It selects 512, 1024
or 2048 MiB according to current usage. A macOS warning caps retention at
1024 MiB. Critical macOS pressure or low available memory on Linux caps it
at 512 MiB. An explicit `--memory-budget-mib` fixes the budget.
Above the budget, CGRX
returns free allocator pages when the platform supports it, then evicts
repository entries if necessary. Active
request allocations can exceed the budget; this is not an operating-system
memory limit. Include the inference child when measuring active memory. The
tokenizer and executable runtime still have a small idle
footprint. Continuation state is independently limited to 32 outstanding handles.
Expired handles return `cgrx.handle_not_found`; rerun `orient` with an appropriate
scope and budget. Snapshot/source guards and on-disk memory versions remain intact.

Across processes sharing `CGRX_RESOURCE_DIR` (default
`$XDG_CACHE_HOME/cgrx/resources-v1`, otherwise `~/.cache/cgrx/resources-v1`), two
tool requests can execute simultaneously. FIFO tickets keep new requests from
bypassing waiters; OS leases release on exit or crash, including crashed waiters.
Admission waits up to 30 seconds, then returns `cgrx.resource_busy` with
`request_started: false`; it never replays a request. Use the same limits and
resource directory for all clients. This bounds active CGRX work; it does not
control how many MCP processes a client starts or total application memory.
Semantic calls pay model startup latency; batches within one call share a
worker. A failed worker returns an error without retrying the operation.
If the MCP process exits, its inference child stops even during model
initialization. A caller can resubmit a request refused before admission;
`request_started: false` distinguishes that case from an uncertain write.

Options include `--max-repos 1`, `--idle-seconds 180`, `--memory-budget-mib N`,
`--max-active-requests 2`, and `--resource-wait-seconds 30`. `status.resource_control`
reports these limits, retention and reclaim counters. Automatic resource control
applies to multi-repository STDIO mode; standalone `--root`/`--state` servers retain
their explicit lifetime behavior. New options require `--multi-repo`.

On macOS and Linux, a single-slot server can keep a large published graph in a
private local worker. The post-request budget includes both the router and its
retained worker. A failed open leaves the previous worktree and its handles
usable. The worker belongs to the current MCP server.

Run `CGRX_TEST_BINARY=target/release/cgrx python3 -m unittest discover -s scripts
-p test_mcp_resources.py` for lifecycle, persistence, admission and 24-session
regressions. The real semantic-model reload case additionally needs
`CGRX_RUN_SEMANTIC_RESOURCE_TEST=1` and an existing model cache.

### Swift compiler evidence

On macOS, `scripts/index_swift.py` (Python 3.11+) can use an existing, current
SwiftPM `description.json` to compile selected modules into a fresh IndexStore.
It emits modules only; it does not link, stage or launch the application. Supply
explicit build/cache directories on the appropriate development volume:

~~~sh
python3 scripts/index_swift.py --repo /absolute/project \
  --description /absolute/project/.build/arm64-apple-macosx/debug/description.json \
  --work-dir /absolute/compiler-artifacts --module-cache /absolute/swift-module-cache
~~~

The default source inventory is `Sources`; repeat `--source-root` to include
other module source directories. Every Swift file in those directories must
belong to the prepared build plan. The producer preserves the plan's target,
SDK, conditional defines and semantic flags, compiles local dependencies first,
and retains native CALL, DYNAMIC, USR and owner roles through the producing
toolchain's public [IndexStore C API](https://github.com/swiftlang/indexstore-db/tree/main/Sources/IndexStoreCAPI).
Standard SCIP references do not retain all those Swift invocation roles.

After a successful build and matching before/after source and input checks, the
producer atomically publishes private `.cgrx/swift-compiler.json`. Keep `.cgrx/`
out of version control: this derived file embeds source text and local paths.
Watched MCP runtimes, including multi-repo serving, consume it automatically.
`status.swift_compiler` reports current, absent or stale evidence and counts
accepted calls/references and unsupported occurrences. Exact USRs and UTF-8
anchors join local source definitions; names never choose an overload. Computed
accessors and local initializers keep their compiler-recorded owner; synthesized
constructors point to their owning nominal declaration. Dynamic dispatch,
inactive branches, external SDK definitions and unsupported bindings retain
coverage gaps. Evidence applies only to this selected compiler configuration.

Generic parameters retain distinct source declarations, including references
through `T.Type`. Native compiler calls also retain their full syntax range
inside prefix/binary expressions and generic construction. This does not make
computed or returned function values into exact calls. Language-defined
`Any`/`Self` type syntax is not reported as a missing user declaration.

Compiler-confirmed operator calls use the exact operator token and native USR,
including overloaded infix, prefix and supported postfix syntax. Operator
declarations retain body dependencies; a same-spelled overload is never a fallback.

Any source edit, added/removed Swift file, changed package/dependency/compiler
input, missing payload or invalid payload withdraws the compiler overlay on the
next refresh and restores unresolved gaps. The payload identity participates in
the graph snapshot, so replacing compiler evidence invalidates old handles.
Regenerate it after source or build-setting changes. CGRX never runs a compiler
as a side effect of a graph query; the portable parser remains available.

## Add observed runtime calls

CGRX can fuse revision-pinned runtime calls with its static graph. It accepts
the compact `cgrx.runtime.v1` NDJSON format and OpenTelemetry OTLP/JSON. Only
function, repository-relative file, line, timestamps, count, revision and
environment are retained; trace IDs, URLs, SQL, arguments and stack traces are
discarded.

~~~sh
cgrx observe import --root /absolute/path/to/repository \
  --input traces.json --format auto --json
cgrx observe status --root /absolute/path/to/repository --json
cgrx observe insights --root /absolute/path/to/repository --limit 20 --json
cgrx observe prune --root /absolute/path/to/repository \
  --before-unix-nanos 1788738444000000000 --dry-run --json
~~~

Use `--input -` for stdin. Pruning requires exactly one of `--dry-run` or
`--apply`. Imports fail closed when their exact Git revision or source hashes do
not match the active graph generation. Runtime evidence is stored separately
from static arcs and does not change normal static traversal results.

`observe insights` deterministically ranks observed hot paths, static/runtime
divergence and caller blast radius. Every row includes the formula inputs,
signals, `refactor_priority`, and `next_action`; it uses no LLM, prompt,
embedding model, model weights, or external AI API.

`analyze_change_impact` in standard and full MCP compares your current tree
with HEAD after edits. Pass `{"base":"HEAD~1","limit":10}` to include the last
commit. The default limit is 20 per section (1–50). The analysis follows
direct incoming calls to modified and added definitions in the live graph,
including callers introduced in the same diff. For deleted definitions it
checks historical callers against current source. Large unrelated files
do not consume the local scan budget. Baseline storage, source verification
and output limits still apply. Start with retained calls to removed definitions,
then inspect changed definitions and consumers with `file_changed: false`.
`review_contract` flags removals and changed declaration prefixes before
the first opening brace. Null means no comparison was available. This
heuristic cannot prove compatibility. Import names and test filenames are
hints. A sibling such as `auth.boundary.test.ts` can match `auth.ts`.
Ambiguous names suppress import hints. Check `partial`, coverage gaps
and truncation before drawing conclusions.
The tool leaves files untouched and suggests tests without executing them.

On a running MCP server, `analyze_change_impact`, `review_change`,
`generate_test_plan` and `validate_change` share one in-memory HEAD impact
report per worktree. Each request refreshes Git and source state. A changed
path set or graph rebuild invalidates the report. Historical bases, truncated
reports, unindexed changes and verification failures bypass reuse. A different
limit can reuse the report if every section fits. Dynamic dispatch gaps remain
visible. `analysis_cache_hit` describes only this shared analysis. Review
findings, test cases and check selection are computed again. Reusing test
results still requires the separate incremental validation option.

`scan_risks` turns the current working-tree diff into snapshot-bound Change
Missions. Calls into the same changed target are grouped, independent path sets
share a parallel group, overlapping path sets gain explicit dependencies, and
coverage gaps block only affected missions. Each plan carries exact finding,
impact and candidate-test indexes plus a reproducible agent handoff with
`llm_used=false`; it never edits code or runs tests. The compact MCP response
keeps the handoff while omitting duplicated proof bodies. See the
[end-to-end benchmark](docs/benchmarks/change-missions-2026-09-07.md).

`check_change_gates` evaluates that evidence as a conservative, configurable
quality gate. Warning findings, blocked missions and coverage gaps are error
rules by default; unverified impacts are warnings. The result distinguishes
`PASS`, `WARN`, `FAIL` and `INCONCLUSIVE`, so missing graph evidence can never
be reported as a clean pass. `fail_on=error|warning|none` controls whether the
reported state would block an agent or CI policy. Thresholds are explicit call
arguments, the response carries exact rule inputs and evidence indexes, and
the algorithm `change_quality_gate_v1` reports `llm_used=false`.
See the [four-case contract benchmark](docs/benchmarks/change-quality-gates-2026-09-07.md).

`check_repository_gates` applies the same explicit policy model to the current
architecture snapshot. It checks package cycles, maximum package fan-out,
maximum symbol fan-in, unresolved repository-local dependencies and graph
coverage. Defaults fail proven cycles, unresolved local dependencies and
coverage gaps; unusually coupled packages or symbols are warnings. Partial or
truncated architecture evidence produces `INCONCLUSIVE` unless an observed
error rule already proves `FAIL`. The gate handoff identifies failed rules and
cycle indexes. Use the matching architecture snapshot to inspect the evidence.
See the
[repository gate benchmark](docs/benchmarks/repository-quality-gates-2026-09-07.md).

Use `suggest_refactors` from the full MCP toolset to inspect similar-function
pairs: shared callees, incoming links, coverage gaps and available runtime observations.
Use `list_quality_candidates` with `kind: "duplicate"` to find existing
reviews. Update a finding with `update_quality_candidate_status`.

## MCP tools

The default [standard toolset](docs/tool-presets.md) covers graph discovery and
agent memory. Start the server with `--toolset full` to add change gates,
quality triage, runtime evidence ingestion and refactor suggestions.
Use [GitHub search](docs/github-examples.md) to find public implementations.

| Tool | Purpose |
| --- | --- |
| status | Snapshot, graph counts, freshness, coverage |
| search_graph | Bounded symbol/body discovery and source-bound AST patterns |
| get_outline | File symbols and definition spans without bodies |
| get_architecture | Paginated packages, proven call, implementation, local-import and static-reference boundaries, hotspots, cycles and weighted semantic communities |
| trace_path | Caller/callee traversal |
| find_usages | Proven direct or transitive incoming call/implementation sites |
| get_code_snippet | Read one definition or a batch, or preview a multi-file patch |
| check_index_coverage | Recorded gaps for paths/scopes |
| orient | Budgeted task context |
| prepare_task_context | Definitions, callers, dependencies, tests and project memory in one call |
| prepare_change_plan | Ranked change candidates and ordered review, edit and test steps |
| prepare_edit_bundle | Verified source ranges, declarations, callers and tests |
| diagnose_failure | Map sanitized log locations to source, local changes and related symbols |
| find_implementation_examples | Rank reusable implementations, show code and related tests |
| review_change | Review diff candidates, consumers and test hints |
| generate_test_plan | Suggest regression cases and preview configured checks |
| prepare_fix | Suggest possible fixes and verification steps for a located failure |
| analyze_change_impact | Changed definitions, consumer review, retained calls and test suggestions |
| validate_change | [Preview or run local tests, lint and type checks](#validate-a-change) |
| expand | Follow-up context using a returned handle |
| memory_record | Persist a sourced fact, episode, procedure or task checkpoint |
| memory_record_batch | Record 1–16 independent notes in one scope with ordered result statuses |
| memory_recall | Retrieve a worktree's memory or explicitly search `@shared` with local multilingual search |
| memory_update | Correct a record with version checking and retained history |
| memory_forget | Remove all versions of a memory from recall and search |
| scan_risks | Candidate relationship risks, tests and deterministic parallel Change Missions |
| check_change_gates | Conservative change gate with explicit pass, warning, failure and inconclusive states |
| check_repository_gates | Architecture gate for cycles, coupling, unresolved local dependencies and graph coverage |
| suggest_refactors | Similar callable bodies, proven relationship evidence and coverage |

`search_graph` searches symbol names by default, including all terms of a query
such as `http request` in `HTTPRequest`, `http_request`, or `HTTP2Request`.
Exact, prefix and substring names retain priority over token matches. Set
`include_body: true` to also find every query term in a symbol body, even when
the terms are separated, and use `language` (`typescript`, `go`,
`java`, `python`, or `rust`) to keep mixed-repository results focused. TypeScript covers
both `.ts` and `.tsx`. Every match reports its literal, token or fuzzy lane
through `matched_by`.
`limit` bounds a page to 1–50 results; `offset` resumes in deterministic order.
Continue with `page.next_offset` and `expected_snapshot: page.snapshot_id` to
reject a changed source snapshot rather than mixing pages. Compact responses
retain every requested match and include the same pagination metadata.

The same managed search is available directly from a terminal:

~~~sh
cgrx search --root /absolute/path/to/repository --query "http request" --language rust
cgrx search --root /absolute/path/to/repository --query "cache expiry" --include-body true --paths 'src/**'
cgrx search --root /absolute/path/to/repository --query 'fetch($$$ARGS)' --match-mode ast --language typescript --paths 'src/**'
~~~

The command prints JSON with source spans, symbol references and pagination.
See [search discovery](docs/search-discovery.md) for ranking, safe continuation
and a reproducible comparison with alpha.17.

Use `get_outline` with a repository-relative source path to inspect its symbols
in source order without paying for function bodies; `limit` defaults to 200 and
is capped at 500.
Python outlines also list proven explicit relative imports, including each local
name, target declaration, file and source evidence. `limit` bounds the symbols
and imports separately; check `imports_truncated` (compact: `imports_more`) as
well as symbol truncation. This covers unique plain function/class declarations
inside regular source packages. [Validation and limits](docs/benchmarks/python-import-evidence-2026-10-08.md).
`get_architecture` groups source files and symbols by the first `package_depth`
path components. It aggregates proven `CALLS` and `IMPLEMENTS` relationships
plus unambiguous repository-local `IMPORTS` and conservative static `REFERENCES`
for Rust, Go, Java, Python and TypeScript/TSX. References require an actual imported
type or qualified symbol usage; calls and unqualified dynamic names are omitted.
External targets stay outside the graph, while ambiguous local targets become
explicit coverage gaps. Every cross-package boundary carries exact source
evidence. Results are bound to the current snapshot and report truncation,
resolution counts and coverage gaps. `limit` bounds every returned architecture
collection and `offset` resumes all collections deterministically;
`page.next_offset` is returned while any collection has more rows. Callers must
keep the snapshot identity stable while walking pages. General traversal remains limited to
`CALLS` and `IMPLEMENTS`. Communities optimize deterministic weighted modularity
over proven package relationships (`CALLS`/`IMPLEMENTS` 4, `IMPORTS` 2,
`REFERENCES` 1). Every community reports internal and cut weight plus cohesion;
the response reports modularity, iteration count and the exact heuristic weights.
The same response also clusters proven `CALLS`/`IMPLEMENTS` at symbol granularity.
Each bounded symbol cluster includes a stable label, representative symbols with
paths and weighted degree, binding packages, edge types and cohesion. Symbols
without a proven internal edge remain visible in `unclustered_symbols` instead
of being assigned speculatively.
`find_usages` resolves an exact target symbol, then returns only proven incoming
`CALLS`/`IMPLEMENTS` edges allowed by `scope`, including callsite path/span and
resolver class. `depth` defaults to 1 and is capped at 4; transitive rows include
`hop` and the immediate `via` target so every step remains inspectable. It fails
on ambiguous symbols unless `path` or `symbol_ref` disambiguates them.

Repeated lexical `search_graph` calls still check the worktree first. Each
runtime keeps up to eight recent pages in memory, skipping responses larger
than 64 KiB of JSON. Reuse requires the same graph, query, scope, language,
body option, offset and limit. AST searches read current source separately.

For several definitions, call `get_code_snippet` with `symbols` instead of
`symbol`. Multi-repo clients also supply the absolute worktree root in `repo`.

~~~json
{"symbols":[{"symbol":"parse","path":"src/parser.rs"},{"symbol":"render","path":"src/view.rs"}]}
~~~

The server refreshes once and returns 1–16 ordered `items` with one shared
snapshot. A missing or ambiguous definition fails the entire request. Add
`path` or `symbol_ref` to disambiguate. Split batches over 1 MiB of source.

To preview edits, send the same selectors with the returned file `source_hash`
and a `replacement` for the entire `source` of each item. The server verifies
the current file bytes, groups edits in source order and returns one `patch`.
Review it and run `apply_patch` from the same worktree root. CGRX writes no
source files. Regenerate the preview if the files change before application.
Preview requires UTF-8 files with LF endings and a final newline. The server
rejects overlapping lines, ambiguous source text and oversized patches.

`search_graph` and `get_outline` return an opaque `symbol_ref` for each
definition. Copy that string into `get_code_snippet`, `trace_path`, or
`find_usages` alongside `symbol` to select a specific overload or same-name
method, including two methods in the same file. Supplied `path` and `scope`
still constrain the selection. Traces return references for their root and
neighbors; usages return references for the selected target and caller.
Compact responses append reference columns without shifting existing columns.
References bind the index location, full snapshot, extraction policy, definition
identity and source hash. After a snapshot change, rediscover the definition;
an outdated reference returns `cgrx.symbol_ref_not_found` without name fallback.
Existing Rust APIs remain available; `SymbolSelector` and the `*_selected`
methods provide exact selection. References are not written to usage logs.
Current responses use the shorter `cgrxs2` encoding of the complete 256-bit
digest. Previously issued `cgrxs1` references remain accepted in their original
index and snapshot. Treat both formats as opaque strings and copy them from
discovery results.

The internal Rust API `Runtime::find_similar` (not advertised by MCP) keeps exact duplicate bodies in `matches` and reports heuristic
near-duplicates, similar structure and shared proven functionality separately in
`similar_matches`. The latter never upgrades a heuristic match into a proven
duplicate. Indexing and watched refresh maintain a bounded snapshot-local
similarity projection from normalized body shingles and definitive
`CALLS`/`IMPLEMENTS` targets; status exposes whether that projection is ready,
complete or truncated. Initial indexing persists a ready projection. Watched
source refreshes invalidate the old projection immediately and rebuild the new
snapshot on a generation-bound background worker; a stale worker cannot publish
into a newer snapshot. While that worker is building, `find_similar` uses a
current direct root scan and reports the background state instead of reusing
stale similarity data.

`suggest_refactors` compares callable bodies within one supported language and
returns pairs for code review. The full response includes the pair `id`,
similarity, shared callees, proven incoming relationships (`incoming_calls`),
syntax checks and available runtime observations. The compact view includes the
candidate ID and up to four incoming source symbols. Each response is tied
to the current revision, working-tree digest and graph generation; the managed
runtime refreshes changed source before analysis. Default-budget requests reuse
the precomputed similarity projection instead of rebuilding body fingerprints,
shingle buckets and candidate pairs on every call. A projection that hit its
pair cap remains usable as a fast candidate layer and marks the response
`partial` with `SIMILARITY_PAIR_BUDGET`; callers that need a wider recheck can
request explicit document/pair budgets and use the bounded direct scan. If the
projection is still building or its document cap was hit, CGRX falls back to
the direct scan. Interpret empty or partial results within the requested scope,
threshold and budgets and check the reported coverage gaps.

Java (`.java`) uses a grammar-backed parser for classes, interfaces, enums,
records, constructors, methods and imports. CGRX proves an unqualified method
call only when the target is unique in the file, belongs to a concrete class
without inheritance, and is not shadowed by a static import. The same proof
covers `this` receivers and singly-typed local, parameter and field receivers
(including `this.field`) when the declared type is a concrete class defined in
the same file with no superclass, no interfaces, no local subclasses and no
overloads of the target. Foreign or unbound receivers, overloads and inherited
calls remain explicit dispatch gaps. Construction sites (`new X()`, `this()`
and `super()`) prove a call edge to the constructor when the type is a
concrete non-abstract class defined in the same file with exactly one
constructor declaration, or to the class itself for the implicit default;
overloaded, generic, anonymous, qualified and imported constructions stay
gaps. A constructor shares its name with the class, so name-only callers
traces over an explicit constructor are ambiguous the same way overloaded
methods are. This
conservative slice participates in graph traversal, usages, runtime overlays,
similar-function discovery without an LSP or model runtime.

See [the Trace MCP reference comparison](docs/reference-trace-mcp.md) for the
evidence behind this search slice and the capabilities that remain separate.

For repeatable local refresh measurements, run:

```bash
cgrx bench refresh --root /absolute/repository --samples 20 --json
```

The report separates managed-runtime open time and one cache-warming refresh
from the measured warm refreshes. It includes p50, p95, maximum, sample count,
snapshot identity, and whether the warmup or any measured sample observed a
graph change. It is a tool microbenchmark; compare identical repositories,
revisions, build profiles, and sample counts.

To measure cold startup with an existing index, launch a fresh server for each
sample and time from process creation through the first MCP `status` response.
Use the same worktree and index generation. CGRX checks TypeScript imports
and references again when opening the index and after worktree changes.
The filename lookup used to check case conflicts is local to each pass.

For end-to-end measurements, time the MCP `status` request separately.
Start the server with `CGRX_STATUS_TIMINGS=1` and the full response profile
to see `refresh_timing.refresh_us` and `refresh_timing.lock_wait_us`.
The gap count includes all matching entries even when the response shows
only the first eight.

### Validate a change

Call `validate_change` with `{}` to preview selected files or
`{"base":"HEAD~1","run":true}` to include the last commit and run checks.
The default base is HEAD. In multi-repo mode also supply `repo`.
The server uses the same evidence as `analyze_change_impact` with limit 50.
Git determines which paths belong to the diff. Ignored TypeScript resolution
inputs can still invalidate graph evidence without becoming suggested edits.

Execution is opt-in. Set the server environment variable `CGRX_VALIDATION`
to a JSON object keyed by canonical absolute Git worktree root. For example,
adapt this configuration to the installed programs and workspace:

```json
{
  "/work/example": {
    "cwd": "clients/web",
    "tests": ["/usr/bin/node", "--test"],
    "lint": ["/work/example/node_modules/.bin/eslint"],
    "typecheck": ["/work/example/node_modules/.bin/tsc", "--noEmit"],
    "timeout_seconds": 60
  }
}
```

Only enable this for trusted clients and code. Programs and repository
plugins inherit the server's permissions and environment, can write files
and access the network, and may expose sensitive output in diagnostics.
There is no sandbox. MCP callers cannot supply commands. Use absolute
executables and a working directory inside the worktree. Checks run in
parallel, so configure independent commands. Omit unused checks. The timeout
per check defaults to 60 seconds (1–300). On Unix the server targets the
process group on timeout. On other platforms it stops the direct child.

The server appends existing selected test paths to `tests` and changed JS/TS
paths to `lint`, relative to `cwd`. The type check receives no extra arguments.
Empty file selections skip the corresponding check. Each result includes
status and, for completed commands, timing, exit code and a short diagnostic
on failure. A passing command only establishes a zero exit code.

For repeated local checks use `{"run":true,"incremental":true}` from the
first request. The worktree backend remembers the last successful invocation
of each check until eviction or restart. A hit returns `cached: true` and
`elapsed_ms: 0`. If every result is reused, `executed` is false. Coverage
warnings still apply. Requests without `incremental` always run fresh.

By default a changed graph snapshot, base, command, selected file list or
Git-visible input invalidates reuse. The server hashes staged and unstaged
working contents plus untracked files. Unsupported inputs such as changed
symlinks, Git errors or more than 64 MiB of changed data disable reuse.
Force a fresh run after external changes such as dependencies installed in
ignored directories, environment changes or updates to external services.

For independent checks the server operator can add
`"independent_files":{"typecheck":["clients/web/tests/example.test.ts"]}`
inside the worktree configuration. Use exact repository-relative filenames
only when the check cannot depend on those files, even transitively. Such
checks use Git-visible content instead of the full graph digest. Files passed
directly to the command always participate. MCP callers cannot set exclusions.

For isolated TypeScript test commands, set `"graph_tests":true` in the
worktree's `CGRX_VALIDATION` entry and call `validate_change` with
`{"run":true,"incremental":true}`. No per-file exclusions are required.
Use this only when the runner executes the selected tests and their local
runtime dependencies follow static imports. Keep it off for workspace-wide
commands, custom loaders, or implicit inputs such as fixtures read from
arbitrary TypeScript files. Use a fresh run after changing external inputs.

CGRX follows indexed `.ts` sources through relative imports, supported
tsconfig aliases, side effects and re-exports. Type-only imports do not
participate. The key includes the selected tests and reachable source
hashes. Unrelated `.ts` edits under the command directory can reuse the
test result. Declarations, `*.config.ts`, `*setup.ts`, other file types and
changes outside that directory still invalidate it. If resolution fails,
sources disagree with the index, runtime loading is detected, or traversal
exceeds 256 files or 4 MiB, the usual whole-snapshot key applies. An explicit
`independent_files.tests` takes precedence. Lint and type checking keep
their existing scope because they can inspect files outside the test graph.

Without a matching configuration the result is `unconfigured`. A changed
graph snapshot during execution produces `stale`. Nonzero exits produce
`failed`. Partial coverage, skipped checks, timeouts or launch errors prevent
an overall `passed` verdict. Inspect individual checks even when the result
is `inconclusive`.

## Maturity and privacy

**Alpha.** Rust Cargo-root resolution covers bounded same-package lib/bin/module
cases. Development builds additionally resolve explicit file-level aliases of
direct crate-root modules (`use crate::worker as api; api::target()`). Grouped forms
`use crate::{worker as api, other as backup}` and
`use {crate::worker as api}` also preserve exact module identity, including comments.
Module-self imports `use crate::worker::{self as api}` and
`use crate::{worker::{self as api}}` resolve the same direct module.
Aliases with nested suffixes (`api::inner::target()`), function aliases
and reexport chains are not covered by this Rust alias proof.

Development builds prove Go method calls through a single local address binding
to an explicit array or slice field element (`shard := &l.shards[i]`). The owner,
element declaration, target method, binding and callsite are tied to the current
source hash. Reassignment, shadowing, interfaces, aliases, generic/imported
elements and promoted methods remain gaps. Both named and unnamed target
receivers are supported. [Go indexed-field evidence](docs/benchmarks/go-indexed-field-evidence-2026-10-08.md)
records the exact source case, compiler checks and compact MCP observations.

Development builds also preserve exact Rust owner and method identity for
`self` / `Self` calls on local structs and enums with only lifetime parameters,
including methods in separate inherent impl blocks. Type/const parameters,
bounded lifetimes, trait dispatch and ambiguous impls remain gaps.
Static `find_usages` includes recursive call sites once without repeating the
traversal. [Rust receiver evidence](docs/benchmarks/rust-lifetime-evidence-2026-10-08.md)
records the measured improvement at that iteration. Development builds now
also resolve explicitly typed parameters when their value/reference type is
the first receiver candidate of a unique same-module inherent method. Exact
parameter, owner, caller and target spans are bound to the current source hash.
Autoref/deref, local constructed receivers, aliases, type/const generics and
shadowed or macro-dependent bindings remain gaps. See
[parameter receiver evidence](docs/benchmarks/rust-parameter-evidence-2026-10-08.md)
for the measured scope and lookup-order checks.

Development builds resolve named imports and bounded named reexports to direct
module-level `const` arrow functions as well as free-function declarations.
Mutable bindings, duplicate declarations and binding writes remain unresolved;
this proves target identity, not runtime initialization order.

TypeScript indexing recovers generic tagged templates such as Prisma's typed
raw queries while preserving source offsets. Type arguments in recovered tags
are omitted from reference evidence. `find_usages` reports exact imported
call sites in inline arrow arguments under their named lexical owner. That
attribution identifies where the callback is written. Execution depends on
the code that receives the callback.

Development builds resolve bounded TypeScript named imports through `baseUrl`
and single-target `paths` mappings, including `@/*` and dotted basenames such as
`time.utils`. Relative JSON `extends` and explicitly declared workspace-package
config exports are supported. Config bytes, missing config paths and workspace
membership are rechecked on refresh. A package-manager link may point to the
verified workspace config package. Competing installed copies, links to a
different package, ambiguity, local shadowing and reassignment remain unresolved.
This is not a full TypeScript compiler resolver: JSONC, overlapping mappings,
fallback arrays, unsupported compiler options and inherited aliases outside the
committed tree can remain unresolved. Extraction revision 21 requires rebuilding older indexes;
managed startup recognizes revision-18 config records and requests reindexing.

External dependencies, reexports, custom module paths, macros and dynamic
dispatch can remain unresolved. No recorded gap does not prove completeness.
Verify findings against source and compiler/tests. No overall superiority over
other code-intelligence tools is claimed.

Telemetry is opt-in via CGRX_USAGE_LOG and contains usage metadata, not raw
queries/source. Treat indexes and logs as private repository data. The local
stdio server trusts its client and can read repositories accessible to the OS
account; it is not a remote authenticated hosting service.

### Session metrics (opt-in)

Write local tool-call metrics with `CGRX_USAGE_LOG` and summarize that same log:

~~~sh
CGRX_USAGE_LOG=./cgrx-usage.jsonl cgrx serve --multi-repo
cgrx usage-report --log ./cgrx-usage.jsonl --json
~~~

## Development

~~~sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --release -p cgrx-cli
python3 scripts/smoke_mcp.py target/release/cgrx
python3 scripts/eval_relationships.py target/release/cgrx
python3 scripts/eval_change_missions.py target/release/cgrx
python3 scripts/eval_refactors.py target/release/cgrx
./target/release/cgrx bench orient --root . --samples 20 --task Runtime --budget 800 --scope 'crates/**' --json
~~~

`bench orient` separates cold runtime open, working-tree refresh, full warm
orientation, one-time preparation, and prepared repacking. This makes the cost
of `orient`/`expand` resumability measurable without mixing it with process
startup. A live MCP session keeps a bounded cache of eight prepared orientations
per snapshot and reuses them across token budgets. `expand` always reuses the
preparation that issued its handle. Any observed source change
invalidates the preparation cache together with expansion handles.

The relationship evaluator copies the public synthetic fixture into a temporary
committed repository, queries the real stdio MCP server, and reports exact
TP/FP/FN, precision, recall and F1 for direct caller-to-callee edges. Its v1
contract covers seven Rust, Go, TypeScript and Python cases, including same-name
package/module competitors and a private Rust target. A changed resolver must
keep the default 1.0 precision and recall thresholds; extend the fixture when
adding a new relationship shape. Truncated traces fail instead of producing
incomplete "exact" metrics.

The refactoring evaluator runs the real stdio tool over seven frozen projects,
rejects changed snapshots and truncated results, and records exact graph-node
identities for manual labeling. It reports response-token cost immediately;
precision remains `null` while any candidate is `unreviewed`.

The [architecture community benchmark](docs/benchmarks/architecture-communities-2026-09-07.md)
records the pinned five-project CGRX/CBM comparison and its limits.

The [Java call graph benchmark](docs/benchmarks/java-call-graph-2026-09-07.md)
adds a fifth call-aware language with positive and same-name negative controls,
plus source-anchored Gson coverage for calls, imports, references and abstention.

## License

[MIT](LICENSE). Bundled tokenizer resources and dependencies retain their
respective notices: [Third-party notices](THIRD_PARTY_NOTICES.md).
