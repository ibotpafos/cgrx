import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const repo = "/fixture";
const snapshot = { repo_revision: "revision", graph_generation: 1, working_tree_digest: "digest" };
const reads = [];
let response;
const context = vm.createContext({
  repoOverride: repo,
  obj: { async context(query) { reads.push(query); return response; } },
  tokens: value => value === "unmeasurable" ? null :
    (typeof value === "string" ? value : JSON.stringify(value)).length,
});
vm.runInContext(readFileSync(new URL("../crates/cgrx-code-mode/src/focus.js", import.meta.url), "utf8"), context);

const row = (path, symbol, source = "abc") => Object.freeze({ path, symbol, source });
const rank = (focus, rows, budget) => Array.from(focus.rank(rows, budget));
const createFocus = vm.runInContext("createFocus", context);
const rows = Object.freeze([
  row("src/cache.js", "readCache"),
  row("src/cache.js", "writeCache"),
  row("src/store.js", "load"),
  row("src/api.js", "parseRequest"),
]);

assert.deepEqual(rank(createFocus(), rows, 9), [0, 2, 3]);
assert.deepEqual(rank(createFocus(), rows, 12), [0, 2, 3, 1]);
assert.deepEqual(rank(createFocus("parse request"), rows, 3), [3]);
assert.deepEqual(rank(createFocus("parse request", ["./src/store.js"]), rows, 6), [2, 3]);
assert.deepEqual(rank(createFocus("cache"), rows, 6), [0, 1]);

const focus = createFocus();
focus.feedback("src/api.js", true);
focus.feedback("src/cache.js", false);
assert.deepEqual(rank(focus, rows, 9), [3, 2, 0]);
focus.feedback("src/api.js", false);
assert.deepEqual(rank(focus, rows, 3), [2]);
assert.deepEqual(rank(createFocus(), rows, 3), [0]);

const sparse = [
  null, {}, row("big", "", "1234"), row("unknown", "", "unmeasurable"),
  { source: "12" }, { source: "3" }, { source: "" }, row("later", "", "x"),
];
assert.deepEqual(rank(createFocus(), sparse, 3), [4, 5]);
assert.deepEqual(rank(createFocus(), sparse, 0), []);
assert.deepEqual(rank(createFocus(), sparse), []);
assert.deepEqual(rank(createFocus(), null, 3), []);
const dependency = { path: "src/decoder.js", symbol: "decode" };
const caller = { path: "src/reader.js", symbol: "read" };
const test = { path: "test/reader.js", symbol: "roundTrip" };
const packet = { repo, snapshot, dependencies: [dependency], callers: [caller], tests: [test], truncated: true };
const definition = { ...test, symbol_ref: "cgrxs2.fixture", source: "roundTrip();" };
response = { repo, snapshot, definitions: [definition] };
const verify = createFocus("verify behavior");
const predicted = await verify.prefetch(packet, 512, 400);
assert.equal(predicted.predictedNext.action, "inspect_test");
assert.equal(predicted.predictedNext.basis, "tests");
assert.equal(predicted.predictedNext.symbol, test.symbol);
assert.equal(predicted.prefetched[0], definition);
assert.equal(predicted.truncated, true);
assert.equal(reads.length, 1);
assert.deepEqual(JSON.parse(JSON.stringify(reads[0])), {
  task: test.symbol, paths: [test.path], budget: 512, include_memory: false,
});

const metadataOnly = await verify.prefetch(packet, 512, 1);
assert.equal(metadataOnly.predictedNext.symbol, test.symbol);
assert.equal(metadataOnly.prefetched, undefined);
response.snapshot = { ...snapshot, graph_generation: 2 };
assert.equal((await verify.prefetch(packet, 512, 400)).prefetched, undefined);
response.snapshot = snapshot;
response.definitions = [{ ...definition, partial: true }];
assert.equal((await verify.prefetch(packet, 512, 400)).prefetched, undefined);

const scoped = await createFocus("verify", ["./src/reader.js"]).prefetch(packet, 512, 400);
assert.equal(scoped.predictedNext.action, "inspect_caller");
assert.equal(reads.at(-1).paths[0], caller.path);
verify.feedback(test.path, false);
assert.equal((await verify.prefetch(packet, 512, 400)).predictedNext.symbol, dependency.symbol);
const count = reads.length;
const foreign = { ...packet, repo: "/other" };
assert.equal(await verify.prefetch(foreign, 512, 400), foreign);
assert.equal(await verify.prefetch(packet, 511, 400), packet);
assert.equal(await verify.prefetch(packet, 512, 0), packet);
assert.equal(reads.length, count);

const compact = {repo, at:"996d28d9a75f@123", working_tree_digest:"tree", callers:[caller]};
response = {...compact, definitions:[{...definition,path:caller.path,symbol:caller.symbol}]};
assert.equal((await verify.prefetch(compact, 512, 400)).prefetched?.[0]?.symbol, caller.symbol);
response.at = "996d28d9a75f@124";
assert.equal((await verify.prefetch(compact, 512, 400)).prefetched, undefined);
console.log("Smart Context ranking and prediction passed");
