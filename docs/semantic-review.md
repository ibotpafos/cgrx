# TypeScript semantic review

The `review` object lists removed exports in changed files, increases in
empty catch blocks, and sources that print identically without comments.
These are inspection hints. An empty catch can be intentional, and comments
may include compiler directives. All three groups remain in test selection.

Use `cgrx semantic-review` in the installed CLI. Pass the Git worktree root and the tsconfig that owns the source and tests. Repeat `--project` for independent programs. The report follows project references and lists the analyzed worktree configs in `projects`.

```sh
node scripts/semantic-review.cjs --root /path/to/worktree --project tsconfig.json --base HEAD
```

All flags are optional and default to the current directory, `tsconfig.json`, and `HEAD`. The command prints one JSON report to stdout and exits with status 0 for a completed review, including an incomplete report or added diagnostics. Invocation and infrastructure errors go to stderr and exit with status 1.

The compiler is resolved from the target project or CGRX checkout. Set `CGRX_TYPESCRIPT` to an existing TypeScript package or absolute `lib/typescript.js` path to override this. The same compiler and installed dependencies are used for both snapshots.

- `base` is the resolved commit SHA. `changed` includes the net staged and unstaged diff against that commit and unignored untracked files. Renames appear as removal plus addition. A virtual baseline restores changed tracked files and hides worktree additions from the compiler, including tsconfig glob expansion. The command creates no checkout and writes no compiler output to disk.
- `diagnostics` reports counts and added/removed entries. Entries are matched by file, category, code, and message with multiplicity. Lines are included for navigation and ignored in matching.
- `contracts` shows added, removed, and changed per-file TypeScript declarations with before/after text. This includes inferred exported types, re-export statements, and ambient declarations. Treat the result as a declaration diff. Re-exported types can change in their defining file while the barrel statement stays the same. Package entry-point compatibility and runtime behavior require separate review.
- `review.behaviorChanges` identifies added, removed, or changed named function bodies and runtime-relevant signature syntax, including parameter defaults. Before and after locations point to the first changed statement or function declaration. A source change can preserve behavior.
- `review.risks` shows new findings with one-based source evidence. Rules include a snapshot of a captured mutable binding used across an await and overwritten afterward, intervals whose handles are unused, and local `node:fs/promises` handles with no visible cleanup or ownership transfer. Rules inspect direct function statements. Runtime scheduling and ownership require separate verification.
- Changed SQL files under `migrations/` are compared for new destructive DDL, column revalidation, truncation, and index builds without `CONCURRENTLY`. Quoted strings, comments, and dollar-quoted bodies are skipped. SQL rules are heuristic and require database and integration coverage.
- `tests.selected` contains current test files reachable through reverse compiler dependencies in either snapshot. Changed source and declaration deltas seed the search. Conventional test names are `*.test.*`, `*.spec.*`, and files under `test`, `tests`, or `__tests__` in the selected program.
- `coverage` counts local files in each compiler graph. When `incomplete` is true, use `reasons` and run the full suite as recommended by `tests.recommendation`. Detected gaps include changes outside the source graph, conventional tests excluded from the project, unresolved imports, non-static imports, impacted ambient declarations, conflicting declarations across projects, failed declaration emit, and changed SQL migrations. Test selection is a reproduction starting point. The command leaves test execution and database changes to the caller.

The graph covers dependencies the configured TypeScript programs resolve. Test runner aliases, setup files, generated inputs, custom naming, and runtime-only relationships may require the full suite. Use a stable working tree while running the review. Historical dependencies are represented by the currently installed packages. A changed package manifest or lockfile triggers the full-suite recommendation.

Run the fixture with `CGRX_TYPESCRIPT=/path/to/typescript node --test scripts/test_semantic_review.cjs`.
