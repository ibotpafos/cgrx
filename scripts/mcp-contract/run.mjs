// Real MCP client output validation, every advertised tool, both wire profiles.
import {Client} from '@modelcontextprotocol/sdk/client/index.js';
import {StdioClientTransport} from '@modelcontextprotocol/sdk/client/stdio.js';
import assert from 'node:assert/strict';
import fs from 'node:fs';import os from 'node:os';import path from 'node:path';import {execFileSync} from 'node:child_process';
const binary=path.resolve(process.argv[2]??'target/release/cgrx');
const fixture=fs.mkdtempSync(path.join(os.tmpdir(),'cgrx-contract-'));
try {
 for(const profile of ['full','token-efficient']) {
  const repo=path.join(fixture,profile);fs.mkdirSync(repo);
  fs.writeFileSync(path.join(repo,'service.ts'),'function alpha(x: number) { const p = x + 1; return p * 2; }\nfunction beta(v: number) { const q = v + 1; return q * 2; }\nexport function configuration() { const endpoint = "https://example.invalid/api"; return endpoint; }\nfunction caller() { return alpha(1) + configuration().length; }\n');
  fs.appendFileSync(path.join(repo,'service.ts'),Array.from({length:30},(_,i)=>`function caller${i}() { return alpha(${i}); }\n`).join(''));
  execFileSync('git',['init','-q',repo]);execFileSync('git',['-C',repo,'add','.']);execFileSync('git',['-C',repo,'-c','user.name=Contract','-c','user.email=contract@example.invalid','commit','-qm','fixture']);
  const client=new Client({name:'cgrx-ci-contract',version:'1'},{});
  await client.connect(new StdioClientTransport({command:binary,args:['serve','--multi-repo','--mode','classic','--response-profile',profile],env:{...process.env,CGRX_TOOLSET:'full',CGRX_MEMORY_EMBEDDINGS:'off',CGRX_QUALITY_POLL_MS:'200',CGRX_INSTALL_PROBE:'1',CGRX_PAPR_SOCKET:''}}));
  const covered=new Set();let tools;let expectedErrors=0;
  const invoke=async(name,args={},allowError=null)=>{
   assert.ok(tools.some(t=>t.name===name),`tool ${name} absent`);covered.add(name);
   try {
    const result=await client.callTool({name,arguments:{repo,...args}});
    assert.equal(result.isError??false,false,`${name}: unexpected tool error`);
    assert.ok(result.structuredContent && typeof result.structuredContent==='object'&&!Array.isArray(result.structuredContent),`${name}: missing structured object`);
    const text=JSON.parse(result.content.find(c=>c.type==='text').text);
    if(profile==='token-efficient')assert.deepEqual(result.structuredContent,text,`${name}: compact text/structured mismatch`);
    return {raw:result.structuredContent,text};
   } catch(error) {
    // Only documented fixture failures are accepted; SDK output-schema errors always fail.
    if(allowError && error.code!==-32600 && allowError(error)){expectedErrors++;return {expectedError:String(error)};}
    throw new Error(`${profile}/${name}: ${error}`,{cause:error});
   }
  };
  try {
   ({tools}=await client.listTools());assert.equal(new Set(tools.map(t=>t.name)).size,tools.length);
   for(const name of ['explain_symbol','find_examples','prepare_candidate_patch','papr_search_calls']) {
    assert.ok(!tools.some(t=>t.name===name),'retired tool is advertised: '+name);
    await assert.rejects(client.callTool({name,arguments:{repo}}),e=>e.data?.code==='cgrx.tool_not_found');
   }
   for(const name of ['list_quality_candidates','get_candidate_details','get_quality_index_status','update_quality_candidate_status'])assert.ok(tools.some(t=>t.name===name),`missing required ${name}`);
   for(const t of tools){assert.equal(t.outputSchema?.type,'object');assert.ok(t.inputSchema.required?.includes('repo'));}
   await invoke('status');await invoke('search_graph',{query:'alpha',language:'typescript'});await invoke('get_outline',{path:'service.ts'});
   const architecture=await invoke('get_architecture',{scope:'**',limit:10});
   assert.ok(architecture.raw.packages.length>0);
   assert.ok(!Object.hasOwn(architecture.raw,'architecture_plan'));
   assert.ok(!Object.hasOwn(architecture.text,'architecture_futures'));
   assert.ok(!Object.hasOwn(architecture.text,'architecture_planner'));
   await invoke('trace_path',{symbol:'alpha',path:'service.ts',direction:'callers',depth:1,limit:10});await invoke('find_usages',{symbol:'alpha',path:'service.ts',limit:10});
   await invoke('get_code_snippet',{symbol:'alpha',path:'service.ts'});
   const symbols=['beta','alpha'].map(symbol=>({symbol,path:'service.ts'}));
   const snippets=await invoke('get_code_snippet',{symbols});
   assert.deepEqual(snippets.text.items.map(item=>item.symbol),['beta','alpha']);
   const preview=await invoke('get_code_snippet',{symbols:snippets.text.items.map(({symbol,path,source_hash,source})=>({symbol,path,source_hash,replacement:source.replace('+ 1','+ 2')}))});
   assert.match(preview.text.patch,/^\*\*\* Begin Patch\n\*\*\* Update File: service.ts\n/);
   assert.ok(fs.readFileSync(path.join(repo,'service.ts'),'utf8').includes('x + 1'));
   const refactors=await invoke('suggest_refactors',{limit:10,min_score:760});
   assert.equal(refactors.text.status,'review_required');
   assert.ok(refactors.text.cols.includes('candidate_id'));
   assert.ok(!refactors.text.cols.includes('strategy_id'));
   if(profile==='full'){
    assert.ok(refactors.raw.candidates.length>0);
    for(const pair of refactors.raw.candidates){
     assert.ok(pair.id.startsWith('refactor1.'));
     assert.ok(Array.isArray(pair.incoming_calls));
     assert.ok(!Object.hasOwn(pair,'projection')&&!Object.hasOwn(pair,'strategies'));
    }
   }
   await invoke('check_index_coverage',{paths:['service.ts']});
   assert.deepEqual((await invoke('analyze_change_impact',{})).text.changes,[]);
   const clean=(await invoke('review_change',{})).text;
   assert.deepEqual(clean.findings,[]);
   const noTests=(await invoke('generate_test_plan',{})).text;
   assert.equal(noTests.executed,false);
   assert.deepEqual(noTests.cases,[]);
   await invoke('generate_test_plan',{run:true},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('generate_test_plan',{limit:0},e=>e.data?.code==='cgrx.invalid_arguments');
   const examples=(await invoke('find_implementation_examples',{task:'alpha',include_memory:false})).text;
   assert.equal(examples.definitions[0].symbol,'beta');
   assert.match(examples.definitions[0].source,/v \+ 1/);
   assert.ok(examples.definitions[0].basis);
   assert.ok(examples.definitions.every(d=>d.symbol!=='alpha'));
   assert.deepEqual((await invoke('find_implementation_examples',{task:'alpha',paths:['missing/**']})).text.definitions,[]);
   await invoke('review_change',{run:true},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('find_implementation_examples',{task:' '},e=>e.data?.code==='cgrx.invalid_arguments');
   assert.equal((await invoke('validate_change',{})).text.status,'unconfigured');
   await invoke('validate_change',{command:'anything'},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('validate_change',{run:'yes'},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('validate_change',{incremental:'yes'},e=>e.data?.code==='cgrx.invalid_arguments');
   assert.equal((await invoke('validate_change',{incremental:true})).text.executed,false);
   await invoke('analyze_change_impact',{limit:0},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('analyze_change_impact',{base:'--help'},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('analyze_change_impact',{runs:[]},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('check_framework_gates',{paths:['service.ts']});await invoke('check_security_gates',{fail_on:'none'});await invoke('scan_risks',{limit:10});await invoke('check_change_gates',{fail_on:'none',limit:10});await invoke('check_repository_gates',{scope:'**',fail_on:'none'});
   const oriented=await invoke('orient',{task:'Find alpha callers',mode:'BOUNDED',budget:400,scope:{include:['**'],exclude:[],relation_kinds:['CALLS','IMPLEMENTS'],max_depth:2}});
   const handle=oriented.raw.next_handles?.[0]??oriented.text.handle??oriented.text.next_handles?.[0]??oriented.text.next?.[0];
   await invoke('expand',{handle:handle??'missing',budget:2000},handle?null:e=>/handle/i.test(String(e))&&[-32602,-32004].includes(e.code));
   await invoke('ingest_runtime_evidence',{input_path:'missing-contract-trace.ndjson',format:'ndjson'},e=>[-32602,-32020].includes(e.code)&&e.data?.code==='cgrx.invalid_runtime_path');
   const list=await invoke('list_quality_candidates',{limit:100});const c=list.raw.candidates.find(c=>c.kind==='hardcode');assert.ok(c);
   const detail=await invoke('get_candidate_details',{candidate_id:c.id});
   assert.equal(detail.raw.candidate.id,c.id);
   const before=fs.readFileSync(path.join(repo,'service.ts'),'utf8');
   await invoke('update_quality_candidate_status',{candidate_id:c.id,status:'confirmed',expected_version:0,reason:'CI contract fixture'});
   let background;for(let i=0;i<50;i++){background=(await invoke('get_quality_index_status')).raw;if(background.phase==='ready'&&background.fresh)break;await new Promise(r=>setTimeout(r,100));}assert.equal(background.phase,'ready');assert.equal(background.fresh,true);
   const record={fact:'Contract test fixture decision',confidence:700,source_kind:'user',source_ref:'contract://fixture/user-note',memory_kind:'semantic'};
   const saved=await invoke('memory_record',record);const id=saved.raw.record?.id??saved.raw.id??saved.text.id;assert.ok(id,JSON.stringify(saved));
   const batchRecord={...record,fact:'Contract batch fixture decision'};
   const batchArgs={records:[record,{...record,confidence:'private invalid input'},batchRecord,batchRecord]};
   const batch=(await invoke('memory_record_batch',batchArgs)).raw.results;
   assert.deepEqual(batch.map(row=>row.status),['duplicate','error','created','duplicate']);
   assert.deepEqual(batch[1],{status:'error',code:'cgrx.invalid_arguments'});
   assert.equal(batch[0].id,id);
   assert.equal(batch[2].id,batch[3].id);
   assert.equal(batch[2].version,1);
   const repeated=(await invoke('memory_record_batch',batchArgs)).raw.results;
   assert.deepEqual(repeated.map(row=>row.status),['duplicate','error','duplicate','duplicate']);
   assert.equal(repeated[2].id,batch[2].id);
   for(const [query,expectedId] of [[record.fact,id],[batchRecord.fact,batch[2].id]]) {
    const batchRecall=(await invoke('memory_recall',{query,limit:5})).raw;
    assert.ok(JSON.stringify(batchRecall).includes(expectedId));
   }
   await invoke('memory_record_batch',{records:Array(17).fill(batchRecord)},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('memory_recall',{query:'Contract test fixture',limit:5});
   const task='alpha Contract test fixture decision';
   const ctx=(await invoke('prepare_task_context',{task})).text;
   assert.equal(ctx.definitions[0].symbol,'alpha');
   assert.match(ctx.definitions[0].source,/x \+ 1/);
   assert.ok(ctx.callers.some(row=>row.symbol==='caller'),JSON.stringify(ctx.callers));
   assert.ok(ctx.memory.some(row=>row.id===id));
   assert.equal(ctx.truncated,true);
   const edit=(await invoke('prepare_edit_bundle',{task})).text;
   assert.equal(edit.definitions[0].line,1);
   assert.match(edit.definitions[0].file_blake3,/^[0-9a-f]{64}$/);
   assert.match(edit.definitions[0].source,/function alpha/);
   assert.ok(edit.callers.some(row=>row.symbol==='caller'));
   const failure=(await invoke('diagnose_failure',{log:'secret-value\nservice.ts(2,34): error TS2322: private-value\nservice.ts:1:5'})).text;
   assert.equal(failure.definitions[0].symbol,'beta');
   assert.equal(failure.failure.code,'TS2322');
   assert.equal(failure.failure.line,2);
   const fix=(await invoke('prepare_fix',{log:'secret-value\nservice.ts(2,34): error TS2322: private-value'})).text;
   assert.equal(fix.fix.status,'proposed');
   assert.equal(fix.definitions[0].symbol,'beta');
   assert.equal(fix.fix.kind,'type_mismatch');
   assert.ok(fix.fix.options.length>=2);
   assert.ok(fix.fix.verify.includes('typecheck'));
   assert.doesNotMatch(JSON.stringify(fix),/secret-value|private-value/);
   const unresolved=(await invoke('prepare_fix',{log:'../outside.ts:1:2',budget:512})).text;
   assert.equal(unresolved.fix.status,'unresolved');
   assert.deepEqual(unresolved.fix.options,[]);
   await invoke('prepare_fix',{log:' '},e=>e.data?.code==='cgrx.invalid_arguments');
   assert.doesNotMatch(JSON.stringify(failure),/secret-value|private-value/);
   const unknown=(await invoke('diagnose_failure',{log:'../outside.ts:1:2'})).text;
   assert.equal(unknown.failure.status,'unresolved');
   assert.deepEqual(unknown.definitions,[]);
   const stack=(await invoke('diagnose_failure',{log:'service.ts:99999:1\n    at caller (service.ts:4:29)',include_memory:false,budget:512})).text;
   assert.equal(stack.failure.line,4);
   assert.equal(stack.memory_status,'disabled');
   await invoke('diagnose_failure',{log:' '},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('prepare_edit_bundle',{task,apply:true},e=>e.data?.code==='cgrx.invalid_arguments');
   const plan=(await invoke('prepare_change_plan',{task})).text;
   assert.equal(plan.status,'review_candidates');
   assert.deepEqual(plan.snapshot,ctx.snapshot);
   assert.ok(plan.memory.some(row=>row.id===id));
   const primary=plan.candidates[0];
   assert.equal(primary.symbol,'alpha');
   assert.match(primary.source,/x \+ 1/);
   assert.ok(primary.steps.some(s=>s.action==='review_caller' && s.symbol==='caller'));
   assert.ok(primary.steps.some(s=>s.action==='add_regression_test'));
   const small=await invoke('prepare_change_plan',{task,budget:512});
   assert.deepEqual(small.raw,small.text);
   assert.equal(small.text.candidates[0].symbol,'alpha');
   assert.ok(small.text.truncated);
   const empty=(await invoke('prepare_change_plan',{task,paths:['missing/**'],include_memory:false})).text;
   assert.equal(empty.status,'no_match');
   assert.deepEqual(empty.candidates,[]);
   assert.equal(empty.memory_status,'disabled');
   await invoke('prepare_change_plan',{task:' '},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('prepare_change_plan',{task,budget:511},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('prepare_change_plan',{task,apply:true},e=>e.data?.code==='cgrx.invalid_arguments');
   const tight=await invoke('prepare_task_context',{task,budget:512});
   assert.deepEqual(tight.text,tight.raw);
   assert.equal(tight.text.definitions[0].symbol,'alpha');
   assert.equal(tight.text.truncated,true);
   const narrow=(await invoke('prepare_task_context',{task,paths:['missing/**'],include_memory:false})).text;
   assert.deepEqual(narrow.definitions,[]);
   assert.deepEqual(narrow.memory,[]);
   await invoke('prepare_task_context',{task:'   '},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('prepare_task_context',{task,budget:1},e=>e.data?.code==='cgrx.invalid_arguments');
   await invoke('memory_update',{id,expected_version:1,reason:'contract update',record:{...record,fact:'Updated contract fixture decision'}});
   await invoke('memory_forget',{id,expected_version:2});
   fs.writeFileSync(path.join(repo,'service.ts'),before.replace('https://example.invalid/api','configured-at-runtime'));
   await invoke('list_quality_candidates',{include_inactive:true});
   const resolved=await invoke('update_quality_candidate_status',{finding_id:c.finding_id,status:'fixed',expected_version:1,reason:'fixture endpoint removed after review'});assert.equal(resolved.raw.still_detected,false);
   fs.writeFileSync(path.join(repo,'service.ts'),before.replace('alpha(x: number)','alpha(x: string)'));
   const review=(await invoke('review_change',{})).text;
   assert.ok(review.findings.some(f=>f.rule==='CONTRACT_CHANGED' && f.line===1 && f.symbol==='alpha'));
   assert.ok(review.findings.some(f=>f.rule==='NO_TEST_HINT'));
   assert.ok(review.consumers.some(f=>f.caller==='caller'));
   const planTests=(await invoke('generate_test_plan',{})).text;
   assert.equal(planTests.executed,false);
   assert.ok(planTests.cases.some(c=>c.symbol==='alpha' && c.kind==='contract'));
   assert.ok(planTests.cases.some(c=>c.kind==='consumer' && c.symbol==='caller'));
   assert.deepEqual(planTests.snapshot,review.snapshot);
   const limited=(await invoke('generate_test_plan',{limit:1})).text;
   assert.equal(limited.cases.length,1);
   assert.equal(limited.truncated,true);
   fs.writeFileSync(path.join(repo,'service.ts'),before);
   assert.deepEqual((await invoke('review_change',{})).text.findings,[]);
   assert.deepEqual([...covered].sort(),tools.map(t=>t.name).sort(),'every advertised tool needs a contract case');
   console.log(`CONTRACT_PASS profile=${profile} tools=${covered.size} expected_negative=${expectedErrors} sdk=1.25.2`);
  } finally {await client.close();}
 }
} finally {fs.rmSync(fixture,{recursive:true,force:true});}
