import assert from "node:assert/strict";
import {createHash} from "node:crypto";
globalThis.__cgrx_digest = text=>createHash("sha256").update(text).digest("hex");
import {readFileSync} from "node:fs";

const source = name => readFileSync(new URL("../crates/cgrx-code-mode/src/"+name+".js",import.meta.url),"utf8");
globalThis.__cgrx_count = text=>text.length;
const identity = {repo_id:1,base_revision:"a",snapshot:{revision:"b"},total_changes:2,coverage_gap_count:2};
const first = {...identity,changes:[1],next_cursor:"next",partial:true,
  site_coverage:{remaining_dynamic:7},
  coverage_gaps:[{code:"PARSER_ERROR_RANGE",path:"a"}],
  page_gap_count:3,page_gaps:[{code:"PARSER_ERROR_RANGE",path:"a"}]};
const last = {...identity,changes:[2],partial:true,
  coverage_gaps:[{code:"PARSER_ERROR_RANGE",path:"b"}]};
let calls;
async function review(...pages) {
  calls = [];
  const obj = {async review_change(args) {
    calls.push(args);
    assert.ok(pages.length,"unexpected review request");
    const page = pages.shift();
    if (page instanceof Error) throw page;
    return page;
  }};
  new Function("obj","repoOverride",source("focus")+source("optimizer")+source("workflows"))(obj,"/fixture");
  return obj.task.prepare({intent:"review fixture"}).review();
}

const result = await review(first,last);
assert.equal(calls.length,2);
assert.equal(result.partial,true);
assert.equal(result.coverage.sites.remaining_dynamic,7);
assert.deepEqual(result.diagnostics.causes.map(({code,count})=>[code,count]),
  [["PARSER_ERROR_RANGE",2],["page_gap_limit",2]]);
assert.ok(result.diagnostics.causes.every(cause=>cause.recommendation));
assert.deepEqual(result.diagnostics.omitted,{findings:0,changes:0,paths:null,unindexedPaths:null,coverageGaps:0,pageGaps:2});
assert.deepEqual((await review(first,last)).diagnostics,result.diagnostics);

const stale = await review(first,new Error("stale review cursor"));
assert.equal(stale.diagnostics.omitted.changes,1);
assert.equal(stale.diagnostics.omitted.coverageGaps,1);
assert.ok(stale.diagnostics.causes.some(cause=>cause.code==="snapshot_changed"));
assert.ok(stale.diagnostics.causes.some(cause=>cause.code==="page_gap_limit"));
assert.equal(stale.next_cursor,null);

const healthy = await review(
  {...identity,coverage_gap_count:0,changes:[1],next_cursor:"next",pagination_only:true,partial:true,truncated:true},
  {...identity,coverage_gap_count:0,changes:[2]}
);
assert.equal(healthy.partial,false);
assert.deepEqual(healthy.diagnostics.causes,[]);

const limited = await review({changes:[],findings:Array.from({length:13},(_,i)=>({path:String(i)}))});
assert.equal(limited.partial,true);
assert.equal(limited.diagnostics.omitted.findings,1);
assert.ok(limited.diagnostics.causes.some(cause=>cause.code==="finding_limit"));

const repeatedCursor = await review(first,{...last,next_cursor:"next"});
assert.equal(calls.length,2);
assert.ok(repeatedCursor.diagnostics.causes.some(cause=>cause.code==="invalid_cursor"));

const cap = await review(...Array.from({length:18},(_,i)=>({
  ...identity,total_changes:19,coverage_gap_count:0,changes:[i],
  next_cursor:String(i+1),partial:true,pagination_only:true
})));
assert.equal(calls.length,18);
assert.equal(cap.next_cursor,"18");
assert.equal(cap.diagnostics.omitted.changes,1);
assert.deepEqual(cap.diagnostics.causes.map(cause=>cause.code),["page_limit"]);

const missing = await review({...identity,changes:[1],coverage_gaps:[]});
assert.equal(missing.diagnostics.omitted.coverageGaps,2);
assert.equal(missing.diagnostics.unresolved,true);
assert.deepEqual(missing.diagnostics.causes.map(cause=>cause.code),["coverage_count_mismatch"]);

const unknown = await review({changes:[],partial:true});
assert.equal(unknown.diagnostics.unresolved,true);
assert.equal(unknown.diagnostics.omitted.coverageGaps,null);
assert.deepEqual(unknown.diagnostics.causes.map(cause=>cause.code),["unexplained_partial"]);
