import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";

const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url), "utf8");
globalThis.__cgrx_digest = text => createHash("sha256").update(text).digest("hex");
globalThis.__cgrx_count = text => text.length;
const repo = "/fixture";
const snapshot = {repo_revision:"a".repeat(40),graph_generation:1,working_tree_digest:"a"};
const at = revision => snapshot.repo_revision.slice(0,12)+"@"+revision;
let searches=0, generation=1, mode="PINNED", partial=false, snippetCalls=0, statusCalls=0, contexts=0;
const obj = {
  async status() {
    statusCalls++;
    return {repo,at:at(generation),freshness:mode,changed:[],more:false};
  },
  async search_graph({query}) {
    searches++;
    await Promise.resolve();
    return {repo,at:at(generation),rows:[[query,searches]],partial};
  },
  async context({task,paths}) {
    contexts++;
    if (paths?.length && (task==="relatedThing" || task==="otherThing")) {
      snippetCalls++;
      return {repo,snapshot:{...snapshot,graph_generation:generation},definitions:[
        {path:paths[0],symbol:task,symbol_ref:"cgrxs2.fixture",source:"return 1;"},
      ]};
    }
    return {repo,snapshot,task,paths,definitions:[],dependencies:[
      {path:"src/related.js",symbol:"relatedThing"},
      {path:"src/other.js",symbol:"otherThing"},
    ]};
  },

};
new Function("obj","repoOverride","ALIAS_TO_CANON","METHODS","DESCRIBE_MAP",
  source("focus")+source("optimizer")+source("workflows"))(
  obj,repo,{search:"search_graph"},["search_graph"],{search_graph:{effect:false}});

const one = obj.task.prepare({intent:"Inspect search"});
const two = obj.task.prepare({intent:"Inspect search"});
await Promise.all([one.call("search",{query:"same"}),two.call("search_graph",{query:"same"})]);
assert.equal(searches,1,"concurrent identical graph operations share one request");
await one.call("search",{query:"same"});
assert.equal(searches,1,"a pinned, unchanged snapshot can reuse a complete result");
assert.equal(statusCalls,1);
generation++;
await one.call("search",{query:"same"});
assert.equal(searches,2,"a different snapshot must invalidate reuse");
mode="WATCHED";
await one.call("search",{query:"same"});
await one.call("search",{query:"same"});
assert.equal(searches,4,"a watched worktree may have live changes");
mode="PINNED";
partial=true;
await two.call("search",{query:"partial"});
await two.call("search",{query:"partial"});
assert.equal(searches,6,"partial results must be re-requested");
await one.call("search",{query:"uncached"});
await one.call("search",{query:"uncached"},{fresh:true});
assert.equal(searches,8,"an explicit fresh read always reaches the backend");

const a = obj.task.prepare({intent:"Same context",sourceBudget:0});
const b = obj.task.prepare({intent:"Same context",sourceBudget:0});
await Promise.all([a.analyze(),b.analyze()]);
assert.equal(contexts,1,"concurrent identical context requests without memory are coalesced");
await a.analyze();
assert.equal(contexts,2,"later context requests can discover new evidence");
const c = obj.task.prepare({intent:"Recall",includeMemory:true,sourceBudget:0});
const d = obj.task.prepare({intent:"Recall",includeMemory:true,sourceBudget:0});
await Promise.all([c.analyze(),d.analyze()]);
assert.equal(contexts,4,"context requests that include memory are independent");

generation=1;
const first = obj.task.prepare({intent:"Inspect related thing",sourceBudget:400});
const response = await first.analyze();
assert.equal(snippetCalls,1);
assert.deepEqual(response.context.prefetched?.map(row=>row.path),["src/related.js"]);
first.feedback("src/related.js",false);
first.feedback("src/other.js",true);
const learned = obj.task.prepare({intent:"Inspect related thing",sourceBudget:400});
assert.deepEqual((await learned.analyze()).context.prefetched?.map(row=>row.path),["src/other.js"]);
generation++;
assert.equal((await learned.analyze()).context.prefetched,undefined,"a different snapshot cannot supply an excerpt");

const receipt={provider:"example",model:"model-a",input:10,output:2,cached:3,eventId:"r1",usd:0.01};
one.importUsage([receipt,receipt]);
assert.equal(one.summary().totalUsd,0.01);
assert.throws(()=>one.importUsage([{...receipt,eventId:"r2"},{...receipt,output:4}]),/Conflicting/);
assert.equal(one.summary().usage[0].output,2,"a failed batch must not partially count");
one.importUsage([{...receipt,eventId:"r1",provider:"another",usd:undefined}]);
assert.equal(one.summary().totalUsd,null,"missing prices remain unknown");
assert.equal(one.summary().usage.length,2);
assert.throws(()=>one.importUsage([{...receipt,eventId:undefined}]),/event ID/);
assert.equal(one.summary().usage[0].output,2);

console.log("Smart context, request reuse and usage import passed");
