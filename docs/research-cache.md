# Shared research cache

Use a stable key that describes the question and its assumptions. Supply every
file the finding depends on, with paths relative to the worktree root.

```sh
cgrx research get 'parser:empty-input:v1' --paths src/parser.rs tests/parser.rs
printf '%s\n' '{"finding":"Empty input is rejected before tokenization.","evidence":["src/parser.rs","tests/parser.rs"]}' |
  cgrx research put 'parser:empty-input:v1' --paths src/parser.rs tests/parser.rs
```

- A hit prints one JSON object and exits 0. A miss or missing dependency on
  `get` exits 1 with empty stdout.
- A successful `put` exits 0 with empty stdout. Invalid arguments, unsafe paths,
  and operational errors exit 2 with a diagnostic on stderr.
- A write accepts one explicit UTF-8 JSON object, up to 16 KiB before and after
  serialization. Include technical findings and evidence references. Keep
  credentials, logs, customer data, and copied source out of the key and payload.
  The cache hashes dependency bytes and stores only the resulting cache identity
  and supplied findings. It treats findings as data.

Linked worktrees share `cgrx-research-v1` under the Git common directory.
Matching key, HEAD commit, HEAD tree, and dependency paths and content produce
the same cache identity, including identical dirty edits in different worktrees.
Dependencies must be regular files. Symlinks and paths containing `..` or
`.git` are rejected. Each invocation accepts up to 32 files of 16 MiB each and
a key up to 256 UTF-8 bytes.

Entries expire 24 hours after writing. Writes prune expired entries and retain at
most 64 entries, evicting the oldest when full. A user-private directory and
files, an exclusive file lock, and atomic replacement protect the shared store.
The implementation requires Git, Python 3.9 or newer, and POSIX filesystem
primitives. Run against a worktree with a commit. If dependencies changed while
you were researching, revalidate the finding before writing it. Cache identity
reflects the worktree when the command fingerprints the declared files.

Test the embedded invocation with `python3 -B scripts/test_research_cache.py`.

## Invalidating results produced while inputs change

Take a stamp before starting research, then pass it to the conditional write.

```bash
stamp=$(cgrx research stamp 'parser:empty-input:v1' --paths src/parser.rs tests/parser.rs)
printf '%s\n' '{"finding":"Empty input is rejected before tokenization."}' |
  cgrx research put 'parser:empty-input:v1' --paths src/parser.rs tests/parser.rs --expect "$stamp"
```

A dependency or HEAD change yields exit 1 and leaves the cache untouched.
Use the same canonical dependency set when taking a stamp, looking up a
finding, and storing it. A stamp checks declared files and HEAD, so include
every input your finding depends on.

## Worker assignments

`cgrx research coordinate TASK` reads one JSON request from stdin. Linked
worktrees coordinate through their private Git common directory. Use a task
key that identifies the work and revision a worker will act on.

```json
{
  "op": "assign",
  "budget": 1200,
  "leaseSeconds": 120,
  "workers": [{"id":"worker-a","budget":700},{"id":"worker-b","budget":900}],
  "jobs": [{"id":"parse","tokens":500,"symbols":[["src/parser.rs","Parser::parse"]]}]
}
```

Each job uses a token estimate and up to 16 canonical path and qualified
symbol pairs. Use the same pair across jobs and worktrees for the same
symbol. A lease reserves those pairs across tasks until completion or expiry.
Distinct symbols in one file can be assigned independently. Each response
lists new assignments with opaque lease IDs, their expiration times as Unix
seconds, jobs pending capacity or a symbol, and the task's token accounting.
Keep lease IDs private to the assigned worker.

Send `{"op":"renew","job":"parse","worker":"worker-b","lease":"…","leaseSeconds":120}`
while it is running. Send `{"op":"finish","job":"parse","worker":"worker-b","lease":"…","tokens":440}`
to finish with measured usage. Use the worker and lease returned by the
assignment. Renewal and completion with a stale lease exit 1. Ask for
assignments again to reassign expired work. It prefers a different worker
when one has capacity. The scheduler accounts for active
reservations and completed usage against both task and worker budgets.
Missing or expired usage consumes the estimate for budget planning and
increments `unreportedAttempts`. `usedTokens` includes only measured tokens.

The scheduler assigns slots and reserves symbols. The dispatcher sends work,
renews leases, and stops a worker that loses its lease before accepting
further changes. The worker must check its lease before committing changes.
Reservations rely on a shared Git common directory and do not lock source
files. Inactive coordination tasks expire after 24 hours.

Run the coordination checks with `python3 -B scripts/test_research_coordination.py`.
