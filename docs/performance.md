# Local performance reports

`cgrx perf` writes versioned JSON to stdout. These commands also run directly from a source checkout with `python3 scripts/performance.py` in place of `cgrx perf`.

```sh
cgrx perf run --allow-command --timeout 30 -- cargo test > baseline.json
cgrx perf run --allow-command --timeout 30 --baseline baseline.json --threshold 15 -- cargo test
cgrx perf profile --allow-command --project ./app --include-labels
cgrx perf profile --allow-command --project ./app --entry tools/workload.py -- --iterations 20
cgrx perf react profiler.json
cgrx perf har session.har
cgrx perf bundle dist/app.js dist/app.css
cgrx perf sql timings.json
```

## Commands and application profiles

`run` reports wall time, CPU time and maximum RSS from OS process accounting. On macOS and Linux, `run` and `profile` also sample process-group members and their descendants about every 50 ms. `peak_tree_rss_bytes` is the maximum sum of resident bytes in an observed snapshot. `process_tree` reports how many snapshots captured a process and the largest number of processes observed together. The sum can count shared pages more than once. Sampling can miss short-lived processes and processes that detach and reparent. Reports omit `peak_tree_rss_bytes` if no process snapshot succeeds.

`profile` runs an application from its project directory. It checks `__main__.py` and `main.py`, the `main` field of `package.json`, and then `main` and `index` files with `.js`, `.mjs`, or `.cjs` extensions. `--entry` selects an explicit script inside the project. Python uses `cProfile` and ranks functions by self time. Node.js uses V8's CPU profiler and ranks functions by the number of samples attributed to them. `hotspots` includes up to ten functions across the whole profile and `project_hotspots` includes up to ten functions defined inside the project. `--include-labels` adds project-relative file paths, line numbers and function names. Use a finite workload that exercises the application code you want to measure.

Both commands require `--allow-command`. The default timeout is 30 seconds. On timeout, the command's process group receives SIGKILL. `profile` also cleans up the group on completion. Escaped processes can survive and a command runs with your environment and filesystem permissions. Use this option for trusted workloads. A process killed before its profiler flushes can still have timing and RSS measurements with `profile_available` set to false.

## Recorded timings

- **react** accepts a JSON array with `actualDuration` in milliseconds or a React DevTools export with `dataForRoots[].commitData[].duration`. With labeled app records, CGRX also counts update records that repeat the preceding input fingerprint for the same profiler instance. Those candidates contribute their durations to `candidate_render_ms`. The fingerprint should cover props, state and context. Give each mounted instance a stable `id` and use the React Profiler phase for `phase`. Missing fingerprints reset the comparison for that instance. DevTools commit timings provide aggregate duration without the fingerprint evidence.
- **har** summarizes request durations from `log.entries[].time` in milliseconds. Concurrent requests contribute separately to the total.
- **bundle** reports the number of supplied files and their total and maximum on-disk sizes in bytes.
- **sql** summarizes recorded timings from a JSON array such as `[{"duration_ms": 3.2}, {"duration_ms": 8.1}]`.

```json
[
  {"id":"list#1","phase":"mount","inputFingerprint":"abc","actualDuration":3},
  {"id":"list#1","phase":"update","inputFingerprint":"abc","actualDuration":5}
]
```

This records one candidate with a duration of 5 ms. An unchanged fingerprint is a lead to inspect, since Profiler boundaries may include other work and the fingerprint can miss inputs.

## Baselines and exit codes

Every subcommand accepts `--baseline` with a successful report of the same kind and version. Profiles must also use the same runtime. A metric is flagged when it increases by more than `--threshold` percent (10 by default). For a zero baseline, any positive value is a regression. The comparison skips sampled RSS or candidate render time if either report lacks it. Use equivalent commands and equivalent input sets. Profiler overhead and sample counts affect comparisons.

Exit codes are 0 for success, 1 for a failed command, 2 for invalid input or a launch error, 3 for a regression, and 124 for a timeout. Command failures and timeouts still emit a measurement report with the actual child exit status. Reports omit workload arguments, input filenames, URLs, query text and render fingerprints. `--include-labels` adds only the project source labels described above. Command stdin, stdout and stderr are disconnected.
