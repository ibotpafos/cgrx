import {createHash} from "node:crypto";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";

const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url),"utf8");
globalThis.__cgrx_count = text=>text.length;
globalThis.__cgrx_digest = text=>createHash("sha256").update(text).digest("hex");
const calls = [];
const review = {repo_id:1,base_revision:"a",snapshot:{revision:"b"},changes:[
  {path:"src/a.js",symbol:"a",change:"modified"}
]};
let verification = {status:"failed",executed:true};
let rollbackError = false;
let verificationError = false;
let reviewReads = 0;
let changeAfterCheck = false;
const obj = {
  async generate_test_plan() {return {...review,tests:[]};},
  async review_change() {
    return changeAfterCheck && ++reviewReads===2 ? {...review,snapshot:{revision:"c"}} : review;
  },
  async verify_change({run}) {
    calls.push(run?"check":"preview");
    if (verificationError) throw new Error("backend failed");
    return run?verification:{status:"preview",executed:false};
  },
  async edit_apply(args) {
    assert.deepEqual(args,{id:"fixture",confirm:true,require_rollback:true});
    calls.push("apply");
    return {state:"applied"};
  },
  async edit_rollback(args) {
    assert.deepEqual(args,{id:"fixture",confirm:true});
    calls.push("rollback");
    if (rollbackError) throw new Error("tree changed");
    return {state:"rolled_back"};
  }
};
new Function("obj","repoOverride",source("focus")+source("optimizer")+source("workflows"))(obj,"/fixture");
const run = options=>obj.task.prepare({intent:"fix fixture"}).run({stages:["verify"],...options});
const edit = {run:true,confirm:true,editId:"fixture"};

await assert.rejects(run({run:true,editId:"fixture"}),/confirm:true/);
assert.deepEqual(calls,[]);
assert.equal((await run()).status,"preview");
assert.deepEqual(calls.splice(0),["preview"]);

const failed = await run(edit);
assert.equal(failed.status,"failed");
assert.equal(failed.diagnosis.stage,"verify");
assert.deepEqual(failed.check,{status:"failed",executed:true});
assert.equal(failed.recovery.status,"rolled_back");
assert.deepEqual(calls.splice(0),["apply","check","rollback"]);

verificationError = true;
await assert.rejects(run(edit),error=>{
  assert.match(error.message,/backend failed/);
  assert.equal(error.diagnosis.stage,"verify");
  assert.equal(error.recovery.status,"rolled_back");
  return true;
});
assert.deepEqual(calls.splice(0),["apply","check","rollback"]);
verificationError = false;

rollbackError = true;
const blocked = await run(edit);
assert.equal(blocked.status,"blocked");
assert.equal(blocked.diagnosis.status,"failed");
assert.equal(blocked.recovery.status,"rollback_unconfirmed");
assert.deepEqual(calls.splice(0),["apply","check","rollback"]);
rollbackError = false;

verification = {status:"incomplete",results:[
  {status:"verified",path:"src/good.js",symbol:"good",executed:true},
  {status:"error",path:"src/a.js",symbol:"a",error:"untrusted-output"}
]};
const incomplete = await run(edit);
assert.equal(incomplete.check.executed,true);
assert.deepEqual(incomplete.diagnosis.targets,[{status:"error",path:"src/a.js",symbol:"a"}]);
assert.equal(incomplete.recovery.status,"rolled_back");
assert.deepEqual(calls.splice(0),["apply","check","rollback"]);

verification = {status:"verified",executed:true};
changeAfterCheck = true;
const stale = await run(edit);
assert.equal(stale.status,"partial",JSON.stringify(stale));
assert.equal(stale.diagnosis.next,"refresh");
assert.equal(stale.recovery.status,"rolled_back");
assert.deepEqual(calls.splice(0),["apply","check","rollback"]);
changeAfterCheck = false;

assert.equal((await run(edit)).status,"verified");
assert.deepEqual(calls,["apply","check"]);
console.log("Task execution, diagnosis and rollback OK");
