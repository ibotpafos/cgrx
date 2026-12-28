// No desktop permissions or live application required.
import {readFileSync} from "node:fs";
import assert from "node:assert/strict";
const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url),"utf8");
const profile = {plugin:"Fixture",version:"1",scale:1};
let ax = [], calls = [], stale = false;
const obj = {
  async computer({steps}) {
    const req = JSON.parse(steps[1][1]);
    calls.push(req);
    if (req.plugin && stale) throw new Error("Profile missing or changed");
    return {local:[req.plugin ? {value:2} : {items:ax,total:ax.length}]};
  },
  async review_change() {return {repo_id:1,base_revision:"a",changes:["long change".repeat(12)],coverage_gaps:["g"],partial:true};},
  async generate_test_plan() {return {cases:[1],partial:true};},
};
new Function("obj","repoOverride",source("workflows")+source("desktop"))(obj,"/fixture");
const win = obj.desktop.app(1).window(2);
assert.equal((await win.observe("Gain",{profile})).via,"visual");
assert.equal((await win.observe("Gain",{profile})).via,"visual");
assert.equal(calls.length,3);
stale = true;
ax = [{name:"Gain",value:0}];
assert.deepEqual(await win.observe("Gain",{profile}),{via:"ax",value:0});
assert.equal(calls.at(-1).fresh,true);
ax.push(ax[0]);
await assert.rejects(win.observe("Gain",{profile}),/Ambiguous/);
assert.ok(calls.every(r => r.op==="readParameters"));
const run = () => obj.workflow.run("review",{delta:true});
const first = await run(), second = await run();
assert.equal(first.review.changes.length,1);
assert.deepEqual(second.unchangedSections,["review.changes","tests.cases"]);
assert.ok(second.review.partial);
assert.deepEqual(second.review.coverage_gaps,["g"]);
obj.review_change = async () => ({repo_id:2, changes:[]});
obj.generate_test_plan = async () => ({cases:[]});
const empty = await run();
assert.deepEqual(await run(),empty);
console.log("Routing, ambiguity, recovery and review delta OK");
