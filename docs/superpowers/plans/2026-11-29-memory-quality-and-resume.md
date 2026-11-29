# Memory quality and checkpoint resume: evaluation plan

**Goal:** Reduce misapplication of recalled notes and shorten time to a correct checkpoint. Evaluate each improvement independently before proposing a default change.

**Baseline:** CGRX v0.1.0-alpha.21. The earlier fixed-corpus pilot scored 30/30 on its baseline and 27/30 under the combined experimental workflow. The three lost cases already had the intended memory ranked first. CG-06 (#136) sped up exact task lookup in isolation; that result does not measure an agent's usual `status → memory_recall` sequence.

**Scope:** This PR only records the design and acceptance gates. The first experiments use the existing MCP calls, schema, Memvid, and hybrid search. No new dependency, storage format, automatic conversation capture, or global instruction change. Keep private fixtures and raw prompts local. Subsequent default changes go in separate PRs.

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
