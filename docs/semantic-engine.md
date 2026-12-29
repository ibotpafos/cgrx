# Local TypeScript semantic engine

Run the Node entry point from a TypeScript project, or pass its root before the operation. The engine resolves an installed TypeScript package from the config directory, project root, or its own location. Set `CGRX_TYPESCRIPT` to an absolute path to a package directory or `lib/typescript.js` to select a compiler explicitly. It requires the JavaScript Compiler and Language Service APIs. Packages exposing only a native CLI or version shim do not qualify. The engine never installs dependencies, emits build artifacts, or executes project source.

```sh
node /path/to/cgrx/scripts/semantic.cjs --root /path/to/project --project packages/web/tsconfig.json graph
```

Use `cgrx semantic` for the installed CLI. `--root` defaults to the current directory and `--project` to `tsconfig.json` relative to the root. Graph, framework, performance, and trace accept repeated `--project` flags and follow project references. Each program uses its own compiler settings and aliases. The report lists the traversed configs in `projects`. Edits and symbol queries use one leaf config.

| Operation | Output |
| --- | --- |
| `graph [FILE]` | Module, symbol, type, inheritance, JSX, call, and data-flow edges. Maps literal HTTP requests to route handlers and recognized Prisma delegates to local models and migration tables. |
| `symbol FILE LINE COLUMN` | Compiler definitions, references and implementations for a source position. |
| `framework [FILE]` | Next.js routes and directives, React hooks and inline effect cleanup, Zod validation, Zustand store calls, Prisma operations and models, Tailwind class attributes and CSS entry directives, SwiftUI state and views, and JUCE audio overrides. |
| `performance [FILE]` | Static indicators for consecutive awaits, loop awaits, fetch and Prisma calls inside loops or recognized array callbacks, Prisma findMany without an explicit take, unstable React dependency literals and client images. |
| `trace ROUTE` | App Router pages or handlers and ancestor layouts, followed through graph edges. Use the declared route pattern, such as `/orders/[id]`. |

All operations print one JSON object on stdout. Errors use stderr and exit status 1. Locations use one-based lines and UTF-16 columns. Edge confidence is `compiler` for a compiler location, `heuristic` for a convention or bounded source match, and `unresolved` when no declaration was found. Syntax findings report `verified: false`.

- Call edges show the static signature, receiver and result types, direct await status, and explicit generic arguments. Finite union receivers or literal member keys can yield separate `dispatch-candidate` edges. A union product above 16 is omitted with a reason. Runtime dispatch is unknown for member calls and other dynamically bound functions.
- Initializer, assignment, argument-to-parameter, and return-expression edges describe local value transfers. Argument mapping stops at a spread and skips rest parameters. Heap aliases, runtime callbacks, and implicit flows are outside this model.
- A literal global `fetch` with a known HTTP method links to a unique static App Router handler. Relative routing at deployment, rewrites, dynamic URLs, and implicit HEAD fallbacks require runtime context. A route trace visits whole files. Prisma links require generated client type evidence and a unique model in the config scope. Table links match mapped names in nearby PostgreSQL migration declarations and do not establish the live schema.
- `graph` and `framework` can analyze supported assets in a native-only root without TypeScript. Swift `@_cdecl` exports link to explicit C or C++ `extern "C"` references when the local export is unique. SwiftUI and JUCE signals are source patterns. Build targets, overload resolution, and ABI compatibility require native tooling. Explicitly selected asset files can return empty evidence. `coverage.skippedAssets` lists skipped symlinks and oversized files.

## Preview, apply and rollback

```sh
node /path/to/cgrx/scripts/semantic.cjs rename src/service.ts 12 17 getCurrentUser > plan.json
node /path/to/cgrx/scripts/semantic.cjs apply plan.json
node /path/to/cgrx/scripts/semantic.cjs rollback JOURNAL_FILENAME
```

| Preview operation | Coverage |
| --- | --- |
| `rename FILE LINE COLUMN NAME` | Compiler rename locations with a conservative name collision check. |
| `add-field FILE INTERFACE FIELD TYPE` | Add an optional field to a top-level interface. |
| `organize-imports FILE` | Run TypeScript's remove-unused mode. |
| `format FILE` | Run TypeScript's document formatter with two-space indentation and the file's line-ending style. |
| `replace-expression FILE LINE COLUMN END_LINE END_COLUMN EXPRESSION` | Replace one complete AST expression with a parsed, parenthesized expression. |
| `replace-expressions FILE LINE COLUMN END_LINE END_COLUMN EXPRESSION` | Apply the same replacement to expressions of the selected AST kind with identical source text in that file. Review matches in each lexical scope. |
| `move-declaration FILE LINE COLUMN END_LINE END_COLUMN DESTINATION` | Use TypeScript's Move to file refactor for one top-level function, class or variable statement. Both files must be existing modules in the program with matching directives. Review module initialization order and cycles. TypeScript can leave consumers such as barrels that need a separate edit. Apply rejects any new diagnostics. |
| `extract-function FILE LINE COLUMN END_LINE END_COLUMN` | Use the first applicable noninteractive TypeScript extract-function action. Preview shows placement and the compiler-generated name. |
| `extract-component FILE LINE COLUMN END_LINE END_COLUMN` | Move a complete static intrinsic JSX element or fragment into a same-file component named `ExtractedComponent`. Expressions, custom tags, spreads, refs and keys are excluded. Review React reconciliation and component identity before applying. |
| `add-parameter FILE LINE COLUMN NAME LITERAL` | Append a defaulted parameter to a named function declaration and update direct calls resolved to that declaration in the program, padding omitted slots with `void 0`. Supports string, numeric, boolean and null literals. Overloads, rest parameters, calls with spreads or extra arguments, and possible name capture are rejected. Indirect calls can use the default. |
| `move-file FILE DESTINATION` | Move one TS/TSX file into an existing directory inside the project with the same extension. TypeScript supplies incoming and outgoing import edits, including re-exports. Config edits and overwrites are rejected. Apply checks the moved layout against the selected config. |

Selection end coordinates are exclusive. All preview commands are read-only. A version 1 plan records its canonical root, config, operation, arguments, per-file before/after hashes and the destination for a move. Each edit gives original and replacement text and a descending UTF-16 offset and length in the compiler's BOM-stripped source.

Apply regenerates the preview from the current program and requires an exact match to the supplied plan. It rejects edits that introduce compiler errors relative to the baseline, using counts per file, code and diagnostic message. Edits are limited to regular UTF-8 TS/TSX source files inside the selected root. Linked files, declaration files and dependency paths are excluded. Explicit side-effect-only imports are preserved by the compiler's remove-unused mode. Check module side effects before removing unused value imports.

Apply and rollback require Python 3 and a filesystem supporting atomic exchange on macOS or Linux. An advisory directory lock serializes transactions and expires when the process exits. Each exchange checks the displaced file against its expected hash. If a simultaneous save is detected the engine tries to restore it and reports any preserved temporary file. Avoid editing during application or rollback.

A move publishes the destination with an atomic no-overwrite rename after the content exchanges. Apply and rollback refuse a conflicting file at the destination. An interruption between exchanges or before the final rename may leave a mixture of original and updated files. Use the private `.cgrx-semantic-*.json` journal created in the project root before the first exchange. Rollback validates every file first, handles a move from either journaled path, skips content already at the original hash and refuses mismatches. Journals and interrupted `.cgrx-semantic-*.tmp` files may contain source text. Keep them out of commits and remove them after inspecting recovery.

## Coverage limits

App Router discovery follows conventional `app/` and `src/app/` paths under the worktree root and configured package directories. Intercepting routes and runtime rewrites are outside scope. Zustand links cover recognized local constant factory initializers and store calls with package-backed signatures. Zod and Prisma analysis depends on visible declarations or import provenance. Loop findings include standard-library array callbacks when their signatures resolve.

File moves cover compiler-visible module references. Paths in assets, scripts, manifests, dynamically constructed strings and configs outside the selected program require separate review. The operation rejects moves that would require rewriting the selected TypeScript config. Moving Next route files can change their URL. Compiler checking cannot prove runtime equivalence.

Run the fixture with `CGRX_TYPESCRIPT=/path/to/typescript node --test scripts/test_semantic.cjs`.

The TypeScript checker emits `implements-member` and `overrides-member`
relationships for compatible explicit instance methods across source files.
These are type relationships. Use call-site evidence to determine execution.
