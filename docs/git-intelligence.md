# Git intelligence

The standalone entry point takes local Git revisions and writes JSON to stdout. Run it from the checkout you want to inspect or pass `--repo` before the subcommand. Use the script path from this source checkout.

```sh
python3 scripts/git_intelligence.py --repo /path/to/project diff main feature
python3 scripts/git_intelligence.py --repo /path/to/project bisect --timeout 60 v1.2.0 HEAD --allow-command -- python3 checks/regression.py
```

The embedded CLI uses the same arguments after `cgrx git`.

## Semantic branch differences

`diff BASE HEAD` compares each committed snapshot with their merge base. For Python, it identifies function, method, class and module-level changes using the AST. Reports include file path, symbol name, line and the kind of change. Formatting and comments leave the AST unchanged. Renamed files appear as removals and additions.

`logical_conflicts` lists two types of evidence.

- `divergent_symbol` identifies the same symbol at the same path with different changes on both sides.
- `changed_contract_used` identifies a changed or removed signature on one side and a changed caller on the other. It uses directly named definitions and top-level imports, including aliases and relative imports.

These are review candidates. Use runtime tests to verify dynamic calls and merged behavior. Unparsed Python and changed files in other languages are listed under `coverage`. Merge bases and all source content come from committed objects.

## Regression bisect

`bisect GOOD BAD` runs a trusted classifier on macOS or Linux. The good commit must be an ancestor of the bad commit. The classifier runs in a temporary Git clone, from the checked-out root of each tested revision. It receives arguments directly and returns `0` for good or `1` for the regression. Any other status, a timeout or inconsistent endpoints aborts the search with exit code `2`. stdout and stderr from the classifier are disconnected. The timeout applies to each trial and defaults to 30 seconds.

The command validates both endpoints, lets Git choose revisions, and returns `first_bad` and the tested revision IDs and outcomes in `trials`. Git state and working-file changes stay inside the clone, which is deleted at exit. Each trial starts without files left by the previous trial. Submodules and local untracked dependencies are unavailable in the clone. The classifier needs to work at every tested revision and should reproduce a consistent pass/fail boundary. The classifier runs with your filesystem permissions. Run only trusted classifiers.
