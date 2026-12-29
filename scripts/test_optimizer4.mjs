import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url),"utf8");
const tokens = value => Math.ceil((typeof value === "string" ? value : JSON.stringify(value)).length/4);
const make = (expression="optimizerFor(undefined,{},0)") => runInNewContext(
  source("focus")+source("optimizer")+source("workflows")+"\n"+expression, {
    repoOverride:"fixture", __cgrx_count:tokens,
    __cgrx_digest: raw => createHash("sha256").update(raw).digest("hex"),
    obj:{}, ALIAS_TO_CANON:{}, METHODS:[], DESCRIBE_MAP:{},
  });
const result = {repo:"fixture",at:"snapshot",payload:{nodes:Array.from({length:64},(_,index)=>({
  path:"src/"+index+"/long-file.js", start:index, end:index+10,
})), obsolete:true},next_action:"inspect rows"};
const updated = structuredClone(result);
updated.payload.nodes[12].start = 30;
delete updated.payload.obsolete;
updated.payload.appended = null;
const job = make();
const first = job.encode(result,"impact",Infinity);
const {out,size} = job.encode(updated,"impact",Infinity);
assert.ok(out.delta);
assert.equal(out.next_action,"inspect rows");
assert.ok(size < first.size/4);
const unpacked = job.read(out.base);
for (const [path, ...replacement] of out.delta) {
  const parent = path.slice(0,-1).reduce((object,key)=>object[key],unpacked);
  if (replacement.length) Object.defineProperty(parent,path.at(-1),{value:replacement[0],enumerable:true,configurable:true,writable:true});
  else delete parent[path.at(-1)];
}
assert.deepEqual(JSON.parse(JSON.stringify(unpacked)),updated);
assert.deepEqual(JSON.parse(JSON.stringify(job.read(out.id))),updated);
assert.ok(job.stats.deltaSaved > 0);
for (const changes of [
  {at:"other"}, {repo:"other"}, {warnings:["keep visible"]}, {partial:true,omitted:7},
  {error:"failed"}, {ok:false}, {id:"owned"}
]) {
  const candidate = {...updated,...changes};
  const packet = job.encode(candidate,"impact",Infinity).out;
  assert.equal(packet.delta,undefined);
  for (const [key,value] of Object.entries(changes)) {
    if (key==="at" && packet.id) assert.equal(job.read(packet.id).at,value);
    else assert.equal(packet[key],value);
  }
}
const constrained = make();
constrained.encode(result,"impact",Infinity);
assert.equal(constrained.encode(updated,"impact",size).out.overBudget,undefined);
const tooSmall = make();
tooSmall.encode(result,"impact",Infinity);
const deferred = tooSmall.encode(updated,"impact",1).out;
assert.equal(deferred.overBudget,true);
assert.deepEqual(JSON.parse(JSON.stringify(tooSmall.read(deferred.id))),updated);

const expired = make();
expired.encode(result,"impact",Infinity);
for (let i=0;i<128;i++) expired.encode({...result,at:"eviction-"+i},"other",Infinity);
assert.throws(()=>expired.read(1),/expired/);
assert.equal(expired.encode(updated,"impact",Infinity).out.delta,undefined);

const publicJob = make('obj.task.prepare({intent:"Inspect fixture",optimize:true})');
publicJob.emit(result,"impact");
const emitted = publicJob.emit(updated,"impact");
assert.ok(emitted.delta);
assert.deepEqual(JSON.parse(JSON.stringify(publicJob.read(emitted.id))),updated);

const diagnostic = {
  status:"partial",warnings:["keep visible"],omitted:7,
  fileChecks:Array.from({length:96},(_,i)=>({path:"src/"+i,kind:"typecheck",command:"node --experimental-strip-types scripts/check-types.mjs",code:i})),
};
const report = make();
const packed = report.encode(diagnostic,"verify",Infinity);
assert.ok(packed.out.fileChecksFrom);
assert.equal(packed.out.warnings,diagnostic.warnings);
assert.equal(packed.out.omitted,7);
const {cols,columns,rows}=packed.out.fileChecksFrom;
const checks=rows.map(row=>{
  const decoded=row.slice();
  for (const [column,dictionary] of columns) decoded[column]=dictionary[row[column]];
  return Object.fromEntries(cols.map((key,i)=>[key,decoded[i]]));
});
assert.deepEqual(JSON.parse(JSON.stringify(checks)),diagnostic.fileChecks);
assert.ok(packed.size < tokens(diagnostic)*0.7);
assert.deepEqual(JSON.parse(JSON.stringify(report.read(packed.out.id))),diagnostic);
console.log(`Optimizer 4 estimates (first / delta, diagnostic raw / packed): ${first.size} / ${size}, ${tokens(diagnostic)} / ${packed.size}`);
