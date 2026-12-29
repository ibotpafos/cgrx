import assert from "node:assert/strict";
import {readFileSync} from "node:fs";

globalThis.__cgrx_count = text => Math.ceil(text.length / 4);
const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/" + name + ".js", import.meta.url), "utf8");
const task = "fix playback";
const snapshot = {revision:"a"};
const obj = {
  async context(args) {
    assert.deepEqual(args, {task,budget:512,include_memory:true});
    return {snapshot,definitions:[{symbol:"play",path:"player.ts",source:"function play() {}"}],
      dependencies:[{definition:0,symbol:"open"}],callers:[{definition:0,symbol:"start"}],
      tests:[{definition:0,path:"player.test.ts"}],test_hints:[{definition:0,path:"audio.test.ts"}],
      memory:[{fact:"Keep playback synchronous"}],memory_status:"ok"};
  },
  async find_implementation_examples(args) {
    assert.deepEqual(args, {task,budget:512,include_memory:false});
    return {snapshot,definitions:[{symbol:"playPreview",source:"x".repeat(4096)}]};
  },
};
new Function("obj", source("focus") + source("optimizer") + source("workflows"))(obj);

const result = await obj.solve({task,budget:512});
assert.equal(result.entry_points[0].symbol, "play");
assert.equal(result.dependencies[0].symbol, "open");
assert.equal(result.consumers[0].symbol, "start");
assert.equal(result.memory[0].fact, "Keep playback synchronous");
assert.equal(result.similar_implementations[0].symbol, "playPreview");
assert.ok(result.similar_implementations[0].source.length <= 512);
assert.equal(result.tests[0].path, "player.test.ts");
assert.equal(result.test_hints[0].path, "audio.test.ts");
assert.ok(result.constraints.includes("snippet_limit"));
assert.equal(result.partial, true);
assert.ok(globalThis.__cgrx_count(JSON.stringify(result)) <= 512);

obj.find_implementation_examples = async () => ({snapshot:{revision:"b"},definitions:[{symbol:"stale"}]});
const stale = await obj.solve({task,budget:512});
assert.equal(stale.entry_points[0].symbol, "play");
assert.deepEqual(stale.similar_implementations, []);
assert.ok(stale.constraints.includes("examples_snapshot_mismatch"));

obj.find_implementation_examples = async () => { throw new Error("unavailable"); };
assert.ok((await obj.solve({task,budget:512})).constraints.includes("examples_unavailable"));
await assert.rejects(obj.solve({task,budget:511}), /budget/);

obj.context = async () => ({snapshot, memory_status:"unavailable", truncated:true,
  definitions:[{symbol:"play"},{symbol:"too large",path:"x".repeat(4096)}],
  callers:[{definition:1,symbol:"orphan"}]});
delete obj.find_implementation_examples;
const limited = await obj.solve({task,budget:512});
assert.deepEqual(limited.entry_points, [{symbol:"play"}]);
assert.deepEqual(limited.consumers, []);
assert.deepEqual(limited.constraints, ["examples_unavailable","context_partial","memory_unavailable","budget_limit"]);
assert.ok(globalThis.__cgrx_count(JSON.stringify(limited)) <= 512);
