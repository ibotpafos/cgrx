# Memory quality and checkpoint resume: evaluation plan

**Goal:** Reduce misapplication of recalled notes and shorten time to a correct checkpoint. Evaluate each improvement independently before proposing a default change.

**Baseline:** CGRX v0.1.0-alpha.21. The earlier fixed-corpus pilot scored 30/30 on its baseline and 27/30 under the combined experimental workflow. The three lost cases already had the intended memory ranked first. CG-06 (#136) sped up exact task lookup in isolation; that result does not measure an agent's usual `status → memory_recall` sequence.

**Scope:** This PR records the design, acceptance gates and experiment results. The experiments use the existing MCP calls, schema, Memvid and hybrid search. Keep private fixtures and raw prompts local. Subsequent default changes go in separate PRs.

## Task 1 — Freeze the evaluation inputs

- [ ] Record the binary SHA and live MCP `build_id`, model/version and settings, tool schemas, fixtures and expected results. Preserve the original 30-case corpus, order, scoring oracle and existing evidence if available; hash the inputs. If the original corpus or oracle is missing, say so; don't reconstruct it and call it the same baseline.
- [ ] Before running a candidate, freeze a separate held-out set with at least 20 cases. Include paired questions about the same note: a past observation, a recorded procedure, and current applicability. Include negative controls for a foreign or missing checkpoint, changed source, different MCP build, missing evidence, and a procedure presented as if it were an observed result.
- [ ] Freeze the additional inputs for the latency arm: one prepared GD worktree and one prepared VEX worktree, the same ready managed index for the two arms within each scenario, and an isolated checkpoint store. Record hashes or revision identities and runtime settings. Never seed or alter the user's working stores.

## Task 2 — Test the accuracy of applying memory

- [ ] Replay baseline and candidate with the same model, order, retrieval output, IDs and source evidence. Change only the instructions for interpreting results; don't change ranking, note text, result count, or lookup budget. Keep the candidate instructions local to the test.
- [ ] Use the following candidate instructions:
  - **Historical observation:** answer from what the note actually says was observed, with the recorded conditions and source. Do not require today's runtime to reproduce a historical result. A note that merely proposes a check does not prove anyone ran it. Attribute uncorroborated claims to the note.
  - **Recorded procedure:** describe what was done or recommended and its scope. Don't present it as newly executed or as proof of an outcome it doesn't record.
  - **Current applicability:** check current inputs independently using the appropriate source, test, or active MCP observation. If relevant evidence is missing or contradicts the note, mark the advice unconfirmed instead of asserting that it works or does not exist.
- [ ] Score decisions per case against the frozen oracle, not retrieval rank. Record correct decisions, misuse of old notes, incorrect abstentions, false confirmations, calls and input tokens. Report paired wins and losses, including each previous regression. Repeat with live MCP on a representative subset of held-out tasks to check that the same policy works when the agent chooses follow-up calls.
- [ ] **Pass:** no loss among cases solved by the contemporaneous baseline on the original or held-out set; fewer misuse cases on the held-out set; zero false confirmations in negative controls. If the baseline already has zero held-out misuse, report no demonstrated improvement rather than relaxing the gate. Show the token and call cost even when correctness improves.

## Task 3 — Measure checkpoint latency and verify parity

- [ ] Use the same alpha.21-or-later release build, advanced only if both arms are pinned to it, and the same multi-repo configuration. Compare:
  - A: `status(repo)` followed by `memory_recall(repo, memory_kind="working", task_id=..., include_code=false)`.
  - B: the same exact `memory_recall` without a preceding `status` in the test harness. Verify that the existing snapshot check runs in the fast path. This experiment does not change the global instruction to call `status` first.
- [ ] Alternate arm order. Collect at least 30 valid pairs per repository in each of the ready-index cold-process and warm-process scenarios. Use separate processes for cold samples, don't present them as a cold disk-cache test, and don't compare a warmed arm with an unprepared arm. Report total wall time to the correct checkpoint (including `status` in A), paired differences, median, p95, graph opens, peak process-tree memory and errors. Keep invalid samples and failed calls visible; they are not successful fast responses.
- [ ] Check contract parity on project and common worktree isolation, correct ID/version/content, missing/expired checkpoint, changed linked source, moved HEAD, damaged/missing generation and unavailable memory. Compare freshness/snapshot and error classification; exercise the managed fallback separately from the ready-index latency runs. Confirm that request B doesn't return another task's checkpoint or displace an unrelated retained graph.
- [ ] **Pass:** identical usable checkpoint results and freshness/error guarantees across controls; at least 20% lower median time to the checkpoint in the cold ready-index test on **both** GD and VEX; no warm-path slowdown beyond measured baseline variability. Publish the raw samples and disclose any p95 or peak-memory regression rather than declaring a blanket win. If the gap is smaller, profile where the remaining time went before further optimization.

## Task 4 — Report and decide separately

- [ ] Record input hashes, commands, raw measurements, per-case scores and two independent pass/fail decisions. No change passes by averaging a speed gain with a loss of correctness.
- [ ] If accuracy passes, propose the interpretation rule alone. If latency passes, propose changing the preliminary-`status` policy **only** for exact checkpoint reads without a query, code enrichment, or history; other memory operations and graph work retain their current rules. Each change needs its own review and reversible configuration diff.
- [ ] If neither passes, keep the current defaults and report the limiting failures. Do not add a new ranker, storage layer, or MCP endpoint to rescue either experiment without separate evidence.

## Experiment results

### Applying recalled notes

The replay recovered the previous 30-case corpus and scoring oracle. Both arms received the same frozen retrieval results, case order, note IDs and sources. The evaluated change added only the interpretation rule from Task 2. The model was `gpt-6.2-sol` at low reasoning effort, run through Codex CLI `0.171.0-alpha.13.2`.

In the exact order of the archived baseline batches, both arms scored 30/30. R3, R4 and R5, the losses in the previous combined experiment, were correct in both arms. Each arm took three model calls. Input tokens were 106,336 for baseline and 104,229 for candidate.

The 24 held-out cases covered six triplets about past observations, recorded procedures and present applicability, plus six additional checks. Both arms scored 24/24 with zero misuse, incorrect abstentions or false confirmations. Baseline and candidate each took three model calls, consuming 89,812 and 90,205 input tokens respectively. The fixed replays reused recorded retrieval and made zero live MCP calls.

The eight-case live follow-up subset scored 7/8 for baseline and 8/8 for candidate against the frozen answer key. Both chose the same MCP checks for a missing checkpoint, the active schema and changed source. On the schema case, the baseline reported what the live check had just verified, while the answer key expected the action of checking before confirmation. Each arm took two model calls and three selected MCP calls, consuming 59,946 and 60,208 input tokens respectively. The subset began with the same frozen notes and allowed one live follow-up per case through the harness.

**Accuracy decision: no demonstrated improvement.** The held-out baseline already had zero misuse, so the candidate did not meet the improvement gate.

### Checkpoint resume latency

Both arms used the official arm64 alpha.21 binary with MCP build ID `ddbe612a56817bea789d71aae25f3b46` and binary SHA-256 `1ff43c34a13b0070090412459c78e440a100d43694a3c473d5799c7e6537d072`. Measurements used an Apple M4 Pro with 24 GiB of RAM on macOS 27.0.1. The server ran in multi-repo mode with one retained repository, a 512 MiB soft retention budget, full toolset and response profile, embeddings disabled and status timing enabled. Within each repository, both arms used the same prepared managed generation and isolated synthetic checkpoint.

Timing started after MCP initialization and included every call in the specified sequence. Cold rows used a new MCP process with a ready index and the existing OS disk cache. Before the timed warm sequence, both arms ran the same untimed `status → memory_recall` sequence to prepare the graph and memory. The process-tree RSS sample covers the entire MCP session, including this warm-up. Each pair alternated execution order with the preceding pair.

Twelve control cases on disposable repositories matched for checkpoint ID, version, content, source freshness and typed errors. The same task ID on sibling or common-scope worktrees resolved to their own records. A missing or expired checkpoint returned no match. Changed linked source was withheld from normal recall and reported as `needs_review` in diagnostic recall. A damaged generation returned `cgrx.repository_unavailable`, and a blocked memory store returned `cgrx.memory_unavailable` in both arms.

Moved HEAD and missing `CURRENT` exercised managed fallback from the same starting states in both arms. Each successful recall agreed with its arm's live snapshot. A ready-index exact read in arm B left an unrelated retained graph available with a cache hit.

The alpha.21 snapshot worker refreshes and verifies the snapshot before dispatching the exact recall. The managed router falls back to the regular graph path if the snapshot worker cannot serve the request. [Snapshot worker](../../../crates/cgrx-cli/src/multi_repo/worker.rs) · [Multi-repo router](../../../crates/cgrx-cli/src/multi_repo.rs)

| Scenario | Valid pairs | Median A → B | p95 A → B | Median paired time saved | Median reduction |
|---|---:|---:|---:|---:|---:|
| GD cold | 30 | 11.847 → 2.480 s | 12.370 → 3.278 s | 9.433 s | 79.1% |
| GD warm | 30 | 2.422 → 1.221 s | 2.554 → 1.280 s | 1.235 s | 49.6% |
| VEX cold | 30 | 4.688 → 2.398 s | 4.940 → 3.109 s | 2.381 s | 48.9% |
| VEX warm | 30 | 1.348 → 0.676 s | 1.399 → 0.700 s | 0.671 s | 49.9% |

All 240 timed responses matched their prepared checkpoint and snapshot. There were zero failed timing samples. Cold arm A opened a graph in 30/30 trials per repository. Cold arm B opened none. Neither timed warm sequence opened a graph, and B was faster in every pair under both conditions. [Raw timing and RSS samples](../../benchmarks/checkpoint-resume-latency-2026-11-29.csv)

| Repository | Median sampled process-tree peak A → B | Highest sampled process-tree peak A → B |
|---|---:|---:|
| GD | 927.3 → 915.4 MiB | 940.2 → 938.5 MiB |
| VEX | 1266.8 → 1269.3 MiB | 1298.3 → 1298.2 MiB |

The RSS series was sampled about every 100 ms. The VEX median session peak increased by 2.4 MiB in B, and its highest sampled peak was effectively equal across arms. These figures cover the complete process lifetime, including warm-up, on one machine.

**Latency decision: passed for the tested exact checkpoint request.** Both cold medians cleared the 20% threshold, every warm pair improved, and all contract controls matched. Propose a separate instruction change allowing a known canonical worktree and known task ID to resume with `memory_recall(repo, memory_kind="working", task_id=..., include_code=false)`. The exception applies to checkpoint-only reads without query, ID or history. Graph work and other memory operations continue to start with `status`.
