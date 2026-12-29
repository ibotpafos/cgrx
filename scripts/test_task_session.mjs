import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";
globalThis.__cgrx_digest = s=>createHash("sha256").update(s).digest("hex");
globalThis.__cgrx_count = s=>s.length;
const source = name=>readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url),"utf8");
const store = new Map();
let digest="one", runs=0;
const review=()=>({snapshot:{working_tree_digest:digest,repo_revision:"head"},repo_id:1,base_revision:"a",
  changes:[{path:"a.js",symbol:"foo",change:"modified"}],changed_paths:["a.js"],changed_path_count:1,total_changes:1});
const obj={
  context:async()=>({}), prepare_change_plan:async()=>({}),
  generate_test_plan:async()=>({...review(),tests:[]}), review_change:async()=>review(),
  verify_change:async({run})=>{if(run)runs++;return {status:run?"verified":"preview"};},
  memory:{
    recall:async({task_id})=>({results:store.has(task_id)?[store.get(task_id)]:[]}),
    record:async r=>{assert(!store.has(r.task_id));const saved={...r,id:"id",version:1};store.set(r.task_id,saved);return saved;},
    update:async({expected_version,record:r})=>{
      assert.equal(store.get(r.task_id).version,expected_version);
      const saved={...r,id:"id",version:expected_version+1};store.set(r.task_id,saved);return saved;
    }
  }
};
new Function("obj","repoOverride",["focus","optimizer","workflows"].map(source).join("\n"))(obj,"/fixture");
const prepare=()=>obj.task.prepare({intent:"fix fixture",paths:["a.js"],optimize:false});
const job=prepare();
await assert.rejects(job.run({run:true}),/confirm/);
await assert.rejects(job.run({stages:["verify","review"]}),/order/);
assert.equal((await job.run({run:true,confirm:true})).status,"verified");
assert.equal(runs,1);
await assert.rejects(job.save({key:"x"}),/confirm/);
assert.equal((await job.save({key:"x",confirm:true})).verified,true);
assert(!JSON.stringify([...store.values()]).includes("fix fixture"));
const fresh=prepare();
assert.equal((await fresh.restore({key:"x"})).status,"restored");
assert.equal(fresh.summary().steps.length,job.summary().steps.length);
assert.equal(runs,1);
digest="two";
assert.equal((await prepare().restore({key:"x"})).status,"stale");
const lesson={path:"a.js",fact:"Use checked fixture",confirm:true};
const first=await job.learn({...lesson,helpful:true});
assert.equal((await job.learn({...lesson,helpful:true})).status,"duplicate");
const corrected=await job.learn({...lesson,helpful:false});
assert(corrected.confidence<first.confidence);
assert.equal(corrected.version,2);
assert.equal(store.size,2);
const writes=[];
obj.edit_apply=async args=>{
  assert.equal(args.require_rollback,true);
  writes.push("apply");return {state:"applied",id:args.id};
};
obj.edit_rollback=async args=>{writes.push("rollback");return {state:"rolled_back",id:args.id};};
const edit={editId:"fixture",run:true,confirm:true,stages:["verify"]};
await assert.rejects(prepare().run({...edit,run:false}),/verification/);
obj.verify_change=async()=>({status:"failed"});
assert.equal((await prepare().run(edit)).edit.state,"rolled_back");
obj.verify_change=async()=>{throw new Error("runner failed");};
await assert.rejects(prepare().run(edit),/runner failed/);
assert.deepEqual(writes,["apply","rollback","apply","rollback"]);
obj.verify_change=async()=>({status:"verified"});
assert.equal((await prepare().run(edit)).edit.state,"applied");
assert.equal(writes.length,5);
let pages=0;
obj.review_change=async({cursor})=>{
  pages++;
  const i=Number(cursor??0);
  return {...review(),total_changes:17,truncated:i<16,next_cursor:i<16?String(i+1):null};
};
assert.equal((await prepare().run()).status,"partial");
assert.equal(pages,18,"verify must not request all 17 pages a second time");
console.log("Task execution, recovery and learning OK");
