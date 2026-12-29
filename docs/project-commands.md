# Engineering commands

Run these commands from a trusted checkout. All paths passed to `project` are relative to the repository root. The CLI embeds the Python and CommonJS entry points. Use Python 3.10+ and Node.js 22+ on macOS or Linux.

| Command | Result |
|---|---|
| `cgrx doctor SOCKET --json` | Existing private daemon diagnostics |
| `cgrx project doctor` | Git state, root manifests, executable availability and local dependency diagnostics |
| `cgrx project history src/main.ts` | Up to 20 local commits following file renames |
| `cgrx project history src/main.py --symbol build` | Up to 20 commits touching the function range in HEAD |
| `cgrx project preflight feature --base main` | Predict merge conflicts between two local commits |
| `cgrx project blame src/main.py --symbol build` | Attribute each line of a function in HEAD, ignoring whitespace and looking for moves and copies |
| `cgrx project pr-summary main --head feature` | Return a compact diffstat from the merge base to the proposed head |
| `cgrx project related-fixes build` | Find up to 20 local fixes that add or remove lines mentioning the symbol |
| `cgrx project claim src/api --ttl 900 --task repair-api` | Reserve a path and descendants and return a private token |
| `cgrx project claims` | List live leases across linked checkouts |
| `cgrx project handoff TOKEN` | Transfer a reservation to the current linked checkout and rotate the token |
| `cgrx project release TOKEN` | Release the reservation from its current owner checkout |
| `cgrx project tests --runner node --base HEAD` | Preview test selection |
| `cgrx project tests --runner vitest --project tsconfig.json --run` | Use semantic review to choose and run tests |
| `cgrx project tests --runner unittest --predict` | Estimate failure risk from overlapping local test history |
| `cgrx project verify --runner vitest --measure-coverage --ui --run` | Measure coverage, broaden the suite when needed and run Playwright |
| `cgrx project regression --runner unittest --target app --function total --args '[2]' --expected 4` | Preview a runnable regression test |
| `cgrx semantic --help` | [Compiler-backed TypeScript navigation, analysis and edits](semantic-engine.md) |
| `cgrx semantic-review --project tsconfig.json --base HEAD` | [TypeScript diagnostics, declarations and affected tests](semantic-review.md) |

## Doctor and history

Doctor checks executables on PATH according to root manifests and lockfiles. It reports direct Node dependency manifests missing under root `node_modules`, declared engine requirements, and common lockfile issues. Dependency checks are local presence checks. Workspaces, Plug’n’Play, transitive packages, and semver compatibility require package-manager-specific checks.

Symbol history uses Git's function-header detection and line-range tracing from HEAD. It takes the first matching identifier. Git attributes can configure language-specific function headers. Overloads, nested symbols, symbol renames, and moves between files may require ordinary file history.

## Reservations

SQLite serializes advisory leases under `~/.local/share/cgrx/leases`. Conflicts return exit 1. Reservations expire after 30 minutes by default. Share the token privately with the receiving agent. The receiver runs `handoff` from its linked checkout. Handoff transfers every path in the reservation atomically, preserves the task label and expiry, and invalidates the previous token. The task label is visible in `claims`. Reservations coordinate consenting callers.

## Cooperative task queue

```sh
cgrx project enqueue fix-api src/api
cgrx project enqueue review-api src/api --after fix-api --high-risk
cgrx project next
cgrx project finish TOKEN --result "Fixed API validation"
cgrx project next --role astra --ttl 900
cgrx project status
```

Enqueue uses a unique task ID and one or more repository paths. Repeat `--after` for dependencies that already exist in the queue. Tasks default to the Sol role. Use `--high-risk` to route a task to Astra. Workers select their role explicitly, with Sol as the default. These labels route work among cooperating workers.

`next` takes the earliest eligible task for the role and atomically reserves all its paths. Tasks can share paths in the queue and run in sequence when their paths overlap. Live manual claims and queued task reservations both prevent concurrent ownership of the same path or its ancestors or descendants. A task becomes eligible only after all its dependencies succeed. An empty `next` returns exit 1.

`finish` requires the live token and the checkout that took the task. Use `--failed` to record a failure. The command stores a result of up to 500 printable characters and releases all paths in the same transaction. Use short, non-sensitive IDs and results. Keep reservation tokens private. Task reservations are completed through `finish`.

TTL defaults to 1800 seconds and accepts 1–86400 seconds. The next lease or queue command recovers expired work for at most three total attempts, then records failure. Stop editing before the lease expires. Expired tokens cannot finish a task, and failed dependencies block downstream work. `status` shows task states, attempts, live owners and expiries, and results across linked checkouts. It omits tokens.

## Test selection and execution

Set `CGRX_BINARY` to the same executable when invoking an explicit binary path or testing an unpublished build. Otherwise the planner uses `cgrx` on PATH. Vitest, Jest and Playwright invoke their existing executable under the repository's `node_modules/.bin`. Playwright also needs its browsers configured by the project. Test execution requires `--run`. A preview for these three runners still loads the TypeScript project through semantic review.

A complete, nonempty semantic plan with up to 64 existing canonical test paths enables focused execution. An unavailable or incomplete review, an invalid or empty selection, or a zero-test or unverified focused run triggers the runner's default full command. A missing file in a successful focused runner report is unverified. A failure with confirmed test results stays visible. Node, unittest and pytest use focused execution for changes limited to existing conventional test files. Cargo and Go use their workspace/package defaults. Runner configuration controls discovery, so full mode covers the runner's configured suite.

`--timeout` sets one budget in seconds for Git selection, semantic review, fallback, and retries. `--retries N` permits up to three additional attempts for Vitest, Jest and Playwright, using failed **files** identified in structured runner output. The default is zero. A test failure followed by a successful verified retry yields `flaky` and exit 0. Playwright's own reported flakes also yield `flaky`. Timeouts return 124. Failed, empty and unverified runs return exit 1. Reports include each attempt, its duration, structured test counts when available, the final 4 KiB of output per attempt, and the first recognizable error from bounded output. Treat logs as potentially sensitive.

Use `--test PATH` up to 64 times for explicit conventional test paths, or `--full` for the runner's default discovery. Unittest, pytest, Cargo, Go and Node use runner summaries to confirm execution. Go uses `go test -json -count=1 ./...`.

### History and cache

Local history keeps the last 20 executions per runner and checkout. It retains duration, outcomes, bounded change paths and observed failed or flaky test paths. It stores no logs. `--predict` reports overlapping runs, how many failed or were flaky, and candidate files from those runs. With no relevant runs, risk is `unknown`. Predictions never change which tests run.

Use `--cache --run` for deterministic suites whose inputs are in the checkout, its process environment and a stable local toolchain. This opt-in assumes no concurrent writers during the run, and no changing external inputs such as services, clocks, files outside the checkout or Git metadata. The key hashes checkout paths, modes, regular file contents including ignored files, internal link targets, the environment, Git commit IDs and the runner invocation. The environment and file contents stay out of the stored result. A hit returns `executed: false` with the earlier test count and duration.

Use `project verify --cache --run` to reuse an exact full primary suite pass. A successful `project tests --test FILE --measure-coverage --run` records which source files the selected test file exercised. On a cache miss, verification runs that file first when all changed paths are existing sources in the observation for the same runner and base. A focused pass still requires full discovery. Missing observations, untracked paths, and changes outside the observed scope go straight to full discovery. Use tests that can run independently without affecting later runs. Add `--full` to skip the focused attempt.

Requested integration and UI suites execute serially. Static PNG comparisons run with up to four workers and return in command-line order. With `--cache`, each comparison can reuse a previous match for the same two image contents, decoder and environment even when unrelated checkout files change.

The cache checks the fingerprint before and after a passing single attempt. An oversized checkout, external symlink, fingerprint error, changing inputs or historical flakes in scope leaves reuse unavailable. The scan limits are 20,000 entries and 256 MiB of file contents. Cache reuse is incompatible with coverage, retries, reproduction and fix checks. `verify` always runs fresh checks.

### Coverage and verification

```sh
cgrx project tests --runner jest --coverage-report coverage/coverage-final.json --base main
cgrx project verify --runner unittest --test test_app.py --measure-coverage --base main --run
cgrx project verify --runner vitest --integration node --ui --run
cgrx project verify --runner unittest --visual screenshots/baseline.png screenshots/current.png --run
```

`--coverage-report` imports Coverage.py JSON, Istanbul JSON or LCOV from the checkout. Use a report from the candidate and run you intend to verify. Imported artifacts carry no independent proof of freshness. `--measure-coverage` measures each attempt. Unittest and pytest trace lines in the runner process and traced Python threads. They expose observed lines and leave unobserved lines unknown. Jest and Vitest request their native coverage reports and require the project's existing coverage provider. Other runners can use an imported report.

Coverage maps evidence to added nonblank source lines relative to `--base`, including untracked source files. It lists covered, missed, excluded and unknown lines. Missing files, unreadable reports, unmeasured lines and out-of-budget input leave coverage `partial`. Line coverage does not measure branch coverage or the strength of assertions.

`verify` automatically broadens a successful focused run to default discovery when fresh coverage is missing or incomplete. Pass `--partial` when an earlier verification stage reported incomplete evidence. The command broadens the run and preserves the unresolved status. Repeat `--integration RUNNER` to run a project's existing integration suite through default discovery. `--ui` runs the configured Playwright suite, including any screenshot assertions it defines. Incomplete primary evidence also selects Playwright when the checkout has a root Playwright config and a local executable. Repeat `--visual BASELINE ACTUAL` to compare existing static PNG screenshots. Comparison uses the installed `ffmpeg` decoder and exact RGBA pixels. It reports changed pixels or a dimension mismatch. Absent tools or invalid screenshots leave the check partial.

All requested checks share `--timeout`. With no `--run`, verification previews the commands and artifacts. Verification exits 0 after a pass, 1 for a failure or incomplete evidence, and 124 after a timeout.

### Failure replay and regression tests

```sh
cgrx project tests --runner unittest --test test_app.py --reproduce --run > before.json
cgrx project verify --runner unittest --check-fix before.json --run
cgrx project regression --runner unittest --target app --function total --args '[2]' \
  --expected 4 --output test_regression.py
cgrx project regression --runner node --target src/api.mjs --function total --args '[2]' \
  --expected 4 --output regression.test.mjs
```

Failure reports use structured errors when available and bounded diagnostic output otherwise. Identical diagnostics share a group. Explicit exception chains attach wrapper errors to the earlier error. Independent errors remain separate. The first actionable diagnostic is a root-cause candidate.

`--reproduce` replays the original failing scope once and checks for its diagnostic signature. Save the original JSON report to replay that scope after editing the code. `--check-fix` validates the checkout, runner and test paths, then rebuilds the test command. It verifies the fix when all identified original failed cases pass. Missing case evidence, skipped cases and changed case names leave the fix unverified.

`regression` generates a Python unittest or Node test for a local callable using positional JSON inputs and a caller-supplied expected JSON result. It previews the source by default. `--output` creates a new conventional test file and fails if the path already exists. Run it against the buggy code to demonstrate the failure, then run it again after the fix.

## Local ranking

Pipe JSON to `cgrx rank` to rank snippets, error summaries or symbols. The existing multilingual E5 model is used only when cached and enabled. A missing model yields `unavailable`. The process does not install weights. Scores are similarity values, not probabilities. This command returns descending pairs of zero-based input indices and scores.

```sh
echo '{"query":"audio playback", "items":["image upload","audio playback stream"]}' | cgrx rank
```

Limit the input to 256 KiB, 1–128 items and 8192 UTF-8 bytes per text. In a long-running session prefer [the native workflows](code-mode.md#engineering-workflows) for context selection and diagnostics.

## Git intelligence

Preflight requires Git 2.38+ and defaults the base to HEAD. It returns resolved commit IDs and a list of conflicted paths. Exit codes are 0 for a clean merge, 1 for conflicts, and 2 for errors. The simulation writes Git objects to a temporary directory, leaving the repository's object store, index and working tree untouched.

Blame uses Git's function-header rules. Git attributes lines to their source commits and paths using whitespace-insensitive matching and move and copy detection. Summary defaults its head to HEAD and shows at most 20 file stat rows plus the totals.

Related fixes searches commits reachable from HEAD for messages starting with `fix`, `bugfix` or `hotfix` and patches with changed lines containing the whole identifier. Body-only edits without a symbol mention can be found with `project history PATH --symbol SYMBOL`.

## Shared cache

Worktrees share disposable parse facts by repository-relative path, content digest and extraction revision. Compatible committed graph data can be reused across commits with compatible identical Git trees without SCIP or Git replacement objects. Published indexes and pending changes remain worktree-local. Cache entries live in the Git common directory under `cgrx-cache-v1-*`. Corruption triggers a rebuild. The shared cache uses coarse automatic oldest-first eviction with a default budget of 1024 MiB. Set `CGRX_SHARED_CACHE_MIB` to change the budget. The project command automatically sets `CGRX_BINARY` to the current CGRX executable.
