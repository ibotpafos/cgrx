# Review coverage

## Reading gap severity

`review_change` labels gaps in both `coverage_gaps` and `page_gaps`.
Unindexed or excluded root README.md, CONTRIBUTING.md and CHANGELOG.md
with nonbinary evidence on that page can be `incidental`. Other gaps
default to `critical`. Neither label clears `partial`. The counters in
`review_precision` refer to the current page. Code Mode aggregates unique
rows in `(await job.review()).review_precision` and
`(await job.run()).review.review_precision` when review ran.
Here `complete` describes classification only.

`site_coverage.remaining_dynamic` counts distinct dynamic sites in changed
files after setting aside unchanged calls. It is a snapshot count, so do
not add it across pages. A null or missing count means site details were
unavailable. The corresponding Code Mode field is
`coverage.sites.remaining_dynamic`.

The C++ resolver follows explicit fields from a typed local or parameter,
including raw pointers and references, in supported free functions with
same-file declarations. Swift cross-file resolution requires a closed SwiftPM
target with explicit source lists under the default Sources directory.
The resolver checks source hashes and skips combined inputs over 2 MiB.
Unresolved builds and ambiguous methods keep their gaps.

`review_change` returns symbol evidence, changed paths and unresolved coverage gaps. For file-only paths it also returns `file_changes`. A `git_numstat` row contains Git's added and deleted line counts, which can be null for binary changes. A `path_only` row records the observed path when Git supplied no counts, including untracked files and collapsed directories. These rows contain metadata and generic check suggestions. Workflow suggestions cover triggers, permissions and jobs. CMake suggestions cover configuration, builds and tests. The file rows and suggestions establish neither graph coverage nor test results.

`generate_test_plan` carries these suggestions as `file_checks` with `verification_status: "unverified"` and includes the review's gaps. A test or check must run separately to produce execution evidence. Review gaps remain unresolved after file evidence or suggestions are added.

## File inventory

On Unix, `file_evidence[].structure` describes current worktree content
when readable within the page budget (256 KiB per file, 2 MiB per page).
JSON and TOML are parsed. YAML, shell, CMake, INI and systemd use lexical
counts only. File evidence also counts leading CSS at-rule lines, Markdown
ATX headings and fenced block openers, and entries in `apps/macos/sources.txt`.
These are lexical markers. For example, a CSS directive can be observed
without parsing the stylesheet, and Markdown headings in block quotes or
list items may be missed.
Git line counts remain independent. Missing, unsupported, binary or oversized
files and links can have no structural counts. The reader does not follow
symlinks, execute scripts or return their source. On other platforms, inspect
the reported status before relying on any counts.

Swift can resolve a receiver from a top-level function parameter whose
explicit annotation uniquely identifies an eligible file-private type in
the same file. Shadowing, overload ambiguity and runtime dispatch still
prevent a definitive edge.

Each review page includes `file_evidence` for the union of its changed and
unindexed paths. Tracked changes have Git numstat counts (null for binary
changes). Regular files without a Git delta have size and, within a shared
2 MiB page budget, a binary flag or line count. The response omits file
contents. Untracked symlinks are recorded as `symlink` with their own size
without reading the target. Unresolved paths retain `path_only`. Git expands collapsed
untracked directories using ignore rules. More than 256 directories, 4096
entries or 1 MiB of names, unreadable listings and invalid UTF-8 leave
directory gaps visible.

Native task review and verification report `coverage.files` separately
from page traversal and graph limitations. Added and deleted line totals
come from Git only. File inventory does not establish dynamic call targets,
recover parser failures or certify test execution.

## Review scope for parser and dispatch gaps

Review and test planning compare diagnostic locations against the selected
base. A unique declaration must have identical bytes, a matching diagnostic
kind and the same relative span. The current file is verified against the
index hash. A dynamic site mentioning an edited declaration stays open.
Unchanged sites are reported separately. This comparison cannot determine
the runtime receiver. Full risk scans and impact analysis retain their
original graph-wide limits.

For unchanged overloads the whole group must match in size, relative offsets
and ordered declaration hashes. A common shift of the entire group is safe
to compare. Changed overloads remain ambiguous.

For Swift declaration separators and conditional casts with nil coalescing,
a temporary syntax pass tries line breaks or explicit grouping. This includes
member calls followed by a cast on the next line.
For paired C linkage guards and conditional string continuations the retry
checks each recognized branch separately. It never invokes a preprocessor.
For C++ it recognizes PLUGIN_API, JUCE_CALLTYPE, the JUCE noncopyable
leak-detector macro, SIGNALSMITH_INLINE, parenthesized unsigned conversions
and empty braced defaults. A paired conditional namespace wrapper is checked
both without the wrapper and as C++ with the namespace. C retries recognize
fixed local FOR and FOR_T definitions with simple arguments (at most 128
expansions), retaining the bounds and loop bodies. The temporary pass checks
the surrounding grammar with a placeholder for a default expression.
The entire temporary tree must parse cleanly. The pass neither type-checks
the code nor changes source files, stored nodes or call edges. Remaining
errors keep the report partial.

`site_coverage` reports `unchanged_dynamic`, `unchanged_parser` and
`reparsed` across the change. These counts repeat on each page. Native
Code Mode exposes the counts once under `coverage.sites`.
`cleared_parser_paths` lists paths on the page with no remaining blocking
parser ranges. Use `check_index_coverage` for the raw diagnostics.
If source verification, the scan budget or syntax recovery fails, the
unresolved diagnostics remain visible.

For full historical reviews CGRX caches the bounded baseline in the existing
Git graph cache. Its key includes the resolved base commit and live snapshot
because these determine which callers and sites fit. Changing either input
causes a miss. A failed checksum triggers reconstruction from Git. Partial
path sets are never published as full baselines. Git replacement refs and
custom Git commands bypass this cache.

For oversized historical indexes, MCP prioritizes incoming edges to removed
definitions within the existing edge limit. If storing all diagnostic sites
would exceed the limit, it retains sites for paths with changed hashes.
Later edits outside that set keep their warnings until the baseline refreshes.
An omitted caller needed for review still triggers `SCAN_BUDGET_EXCEEDED`.

With `CGRX_AUTO_COMPILER=1`, review can retry up to four changed TypeScript
or TSX files with outstanding parser errors. It starts no new retries after
four seconds and allows four seconds per Node query. The TypeScript service
reads a hash-verified copy in isolation. Only a complete response with zero
syntactic diagnostics clears those ranges for review. This does not check
types, fill missing graph nodes, or remove dynamic dispatch warnings.

## Pagination

A page with `pagination_only: true` still reports `partial: true` until
the cursor is consumed. During an expanded review Native Code Mode drops
that reason only after the pages and counts reconcile. Missing markers,
omitted evidence, ambiguous symbols and unresolved gaps stay conservative.

The stable `coverage_gap_count` excludes issues discovered only while inspecting
callers on an individual page. Read `page_gaps` and `page_gap_count` on each
page and merge path/code pairs. This keeps the cursor stable when successive
symbols have different callers. A page-local overflow leaves coverage incomplete.

- Pass the returned opaque `next_cursor` as `cursor` on the next `review_change` request with the same repository and base. Continue until `next_cursor` is null, including when `changes` is empty.
- Each page advances up to `limit` rows independently through `changes`, `changed_paths`, `unindexed_changed_paths` and `coverage_gaps`. The corresponding totals are `total_changes`, `changed_path_count`, `unindexed_changed_path_count` and `coverage_gap_count`. A gap total counts path/code pairs. File rows are derived from the page's paths and gaps, so a path can appear on multiple pages. Findings, test hints and parser ranges remain bounded summaries.
- `partial` reflects unresolved coverage and evidence limitations as well as truncation. `truncated` can remain true when `next_cursor` is null if a separate evidence limit was reached. Collect pages against a stable worktree. Cursor validation includes the graph snapshot and observed changed-path set. Same-path edits to files outside the graph can leave that identity unchanged.

### Additional evidence

Inspect `file_evidence[].structure.semantic` for supported script, service,
CI, CMake, package and Swift source manifest checks. The manifest check counts
exact duplicate entries and entries with absolute, parent or nonportable path
syntax. It does not open listed files. These checks inspect text without executing
the project. They cannot establish runtime behavior or resolve missing calls.

A direct C++ object declaration or a Swift immutable local initializer can
identify a unique method in the same file. Review still requires a current
call edge at the corresponding span. Ambiguous targets remain visible.
