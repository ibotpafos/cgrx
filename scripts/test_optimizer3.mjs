import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url),"utf8");
const tokens = value => Math.ceil((typeof value === "string" ? value : JSON.stringify(value)).length/4);
const make = (known,columns = true) => runInNewContext(
  source("focus")+source("optimizer")+source("workflows")+
  (columns ? "" : "\npackResultColumns=()=>undefined;")+"\noptimizerFor(known,{},0)", {
    repoOverride:"fixture", known, __cgrx_count:tokens,
    __cgrx_digest: raw => createHash("sha256").update(raw).digest("hex"),
    obj:{}, ALIAS_TO_CANON:{}, METHODS:[], DESCRIBE_MAP:{},
  });
const rows = Array.from({length:48},(_,index)=>[
  index%2 ? "src/runtime/integration/large_source_file.rs" : "src/runtime/secondary/another_source_file.rs",
  index,
]);
const value = {repo:"fixture",cols:["path","line"],rows,next_action:"inspect rows"};
assert.throws(()=>make({repo:"fixture",hashes:Array(1)}),/known-result/);
const optimizer = make();
const {out,size} = optimizer.encode(value,"search",Infinity);
const {id,rowsFrom:{columns,rows:packed},...rest} = out;
const restored = packed.map(row=>{
  const cells = [...row];
  for (const [column,values] of columns) cells[column] = values[cells[column]];
  return cells;
});
assert.equal(JSON.stringify(restored),JSON.stringify(rows));
assert.deepEqual(JSON.parse(JSON.stringify(rest)),{repo:value.repo,cols:value.cols,next_action:value.next_action});
assert.equal(JSON.stringify(optimizer.read(id)),JSON.stringify(value));
assert.equal(JSON.stringify(optimizer.resolve("@"+id+".0")),JSON.stringify({path:rows[0][0],line:0}));
assert.equal(size,tokens(out));
assert.ok(size < tokens(value)/2);
const baseline = make(undefined,false).encode(value,"search",Infinity).size;
assert.ok(size < baseline);
assert.equal(optimizer.stats.columnSaved,baseline-size);
assert.equal(make().encode(value,"search",size).out.overBudget,undefined);
assert.equal(make(undefined,false).encode(value,"search",size).out.overBudget,true);

const diverse = {cols:["path"],rows:Array.from({length:10},(_,i)=>["file-"+i])};
assert.equal(make().encode(diverse,"search",Infinity).out,diverse);
const foreign = {...value,repo:"other"};
assert.equal(optimizer.encode(foreign,"search",Infinity).out,foreign);
assert.equal(optimizer.known().hashes.length,1);
const oversized = {text:"x".repeat(524288)};
assert.equal(optimizer.encode(oversized,"search",8).out,oversized);
assert.equal(JSON.stringify(optimizer.read(id)),JSON.stringify(value));
const tiny = make();
const deferred = tiny.encode(value,"search",1);
assert.equal(deferred.out.overBudget,true);
assert.equal(tiny.stats.budgetOverrun,deferred.size-1);
assert.equal(make().encode(value,"search",32).out.overBudget,true);
console.log(`Optimizer fixture (raw / v2 / v3): ${tokens(value)} / ${baseline} / ${size} estimated tokens`);
