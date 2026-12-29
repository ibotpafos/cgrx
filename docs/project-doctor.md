# Project Doctor

Project Doctor reads the current checkout and writes a JSON report. Use the script path from the CGRX source checkout.

```sh
python3 scripts/project_doctor.py --root /path/to/project
```

The embedded CLI uses `cgrx project-doctor --root /path/to/project`. `--root` defaults to the current directory. The report exits with code zero when diagnostics are available, even when it contains findings.

## Diagnostics

| Report field | Evidence |
|---|---|
| `version_conflicts` | Root npm dependency versions from `node_modules` or `package-lock.json`, peers of installed root dependencies, the available Node version against `engines.node`, the active Python environment against `pyproject.toml`, and fixed Rust toolchain versions against Cargo's `rust-version`. TOML checks require Python 3.11+. |
| `missing_packages` | Required root npm dependencies and peers missing from `node_modules`, and unconditional Python project dependencies missing from the current interpreter's environment. |
| `unassessed_versions` | An unavailable local version or a requirement the checker cannot interpret. npm checks stable numeric versions, exact and partial ranges, wildcards, comparison operators, caret, tilde, hyphen ranges and unions. Python checks numeric constraints, wildcard equality and compatible releases. |
| `unused_packages` | Installed direct npm packages without an observed static or string-literal import, use by an installed peer declaration, or matching command in `package.json` scripts. |
| `unused_code` | Undecorated private top-level Python function and class names with no observed references in scanned Python files. |
| `cycles` | Groups of files connected by a cycle of Python imports or literal JavaScript and TypeScript relative imports. |
| `stale_docs` | Broken relative Markdown links, unresolved heading fragments and line ranges extending past the target file. |
| `coverage` | Scanned file counts, unreadable inputs and Python syntax the current interpreter could not parse. |

Project Doctor uses tracked and non-ignored untracked files when Git is available. It skips common dependency and build directories. The npm check uses the root manifest plus the installation at that root. Workspace and transitive resolution require a package manager audit. Runtime-computed paths, module aliases and framework discovery require separate inspection. Documentation checks use local paths and simple Markdown headings. Remote links, reference-style links and prose may need separate review. Treat unused-code and unused-package findings as candidates before removing anything.

## Single-file compiler evidence

Run `cgrx project-doctor compiler src/main.rs --root "$PWD" --query symbols`
or choose `--query diagnostics`. The check runs on demand on an isolated
copy of one file (up to 2 MiB). It uses clangd, sourcekit-lsp, rust-analyzer
or Node and TypeScript from an external tsc installation on PATH. Select
a Rust toolchain containing rust-analyzer if necessary. Check status and
truncation before using results. Missing imports and build flags can affect
diagnostics. This check does not load the workspace or change graph coverage.

## Compiler evidence in an index report

```sh
cgrx index --root "$PWD" --state /path/to/state --json --compiler-evidence src/main.rs
```

Pass one repository-relative, indexed source path. The opt-in checks up to
2 MiB of UTF-8 source against the published index's file hash and asks the
same standalone backend for document symbols. It runs on cache hits as well
as newly published indexes. Python 3 and the backend must be available on
PATH outside the repository. The backend works in a temporary workspace
with a copy of the verified bytes, with no project build or manifest loading.

Read `compiler_evidence.status` before using its `items`. An `observed` response
can contain zero results and returns up to 100 top-level symbols. The
`truncated` field indicates additional top-level results. `unavailable` and
`inconclusive` preserve gaps with a reason while the index command still
returns its normal snapshot. Backend queries have a 20-second deadline,
plus a version probe of up to 5 seconds for rust-analyzer. This evidence is
scoped to one standalone file and lives in the JSON report. Graph queries
continue to use the published index and any imported SCIP edges.

## Publishing TypeScript calls

`cgrx index --root "$PWD" --state /path/to/state --json --compiler-calls src/app.ts`
uses the TypeScript checker on an isolated source file. Installations need
Python, Node and tsc on PATH outside the project. Preview the candidates
with `cgrx project-doctor compiler src/app.ts --query calls`.

The checker selects static calls on the declaring class and direct
`new A().method()` calls with a single matching declaration. Calls through
parameters, imported types and overloads remain outside this subset.
This is static evidence. Runtime replacement of methods is not modeled.
The SCIP importer verifies source bytes and exact spans before publishing
edges. Check `scip_edges` in the index report (omitted for zero).
Use one file up to 2 MiB and 100 candidates. Unsupported inputs, missing
tools and truncated results fail this opt-in command. Use the same flag
when rebuilding. It cannot be combined with `--scip`. Normal managed
indexing does not invoke external compilers automatically.

## Native source sets

For trusted code, use `cgrx project-doctor compiler lib.rs --query check --source helper.rs`.
Repeat `--source` to copy up to 127 dependencies alongside the entry point
in a temporary workspace. Paths are relative to `--root` (default current directory).
Each file is limited to 2 MiB and the set to 8 MiB. The operation uses installed
compilers and a 20 second deadline. It does not launch build scripts or run the result.
The workspace is not an OS sandbox. Compilers can read system or absolute paths.

Rust uses rustc 2021 library metadata and follows module declarations.
Clang++ checks a C++20 translation unit with the copied root on its include path.
Swift type-checks all supplied files together as a library. The `files` count
includes all copied inputs, even unused headers. Check `passed` in the JSON
response. A null result means the compiler was unavailable or timed out.
This explicit check neither supplies package dependencies nor adds call edges.

## Automatic TypeScript evidence

With `CGRX_AUTO_COMPILER=1`, managed graph refreshes rank `.ts` and `.tsx`
callers by potential direct method calls and check up to 64 files per
repository in one TypeScript language service. It can follow indexed local
relative imports, import aliases, and re-exports to a concrete class method
in another file. Selection prioritizes same-file classes, then receivers
bound by relative imports. Up to four additional candidate files can be
selected for imports without a matching class name. Unbound receivers stay
unresolved. The service uses fixed compiler options and only loads indexed
TypeScript sources and the compiler's standard library. Project configuration,
package resolution, plugins, and runtime code are outside this scope.

The Node query has a four-second batch timeout. If a mixed batch fails,
the owner can retry once with just the callers matching a local class.
Other callers remain counted as failed. Each caller has a 100-call
limit. The batch accepts up to 128 source files and 8 MiB of source, with
a 2 MiB limit per file. The owner verifies the bytes of every loaded source
against the graph's path hashes before publishing exact call edges. It reuses
a successful batch while the selected callers, eligible paths, and hashes
of loaded dependencies match. A dependency edit, deletion, or change to the
eligible path set invalidates the batch. Explicit SCIP inputs take
precedence. Full status shows checked files, confirmed edges, failed files,
and omitted candidates under `auto_compiler`. Evidence affects snapshot
identity and is held in the runtime. Clangd, SourceKit LSP, and rust-analyzer
project-doctor queries still run in isolated single-file sessions. Review
can also retry TypeScript syntax independently of these call counts, as
described in [review coverage](review-coverage.md).
