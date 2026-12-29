// The existing Code Mode store handles persistent, user-defined scripts.
const countTokens = globalThis.__cgrx_count;
const tokens = value => {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return typeof text === "string" && text.length <= 262144 ? countTokens(text) ?? null : null;
};
let previousReview;
let previousContext;
if (obj.context) obj.solve = async ({task,budget=2400} = {}) => {
  if (typeof task !== "string" || !task.trim() || Array.from(task).length > 1024)
    throw new Error("Expected task of 1..1024 characters");
  if (!Number.isInteger(budget) || budget < 512 || budget > 8000)
    throw new Error("Expected budget of 512..8000 tokens");

  const [context, examples] = await Promise.all([
    obj.context({task,budget:Math.max(512,Math.floor(budget*3/4)),include_memory:true}),
    obj.find_implementation_examples?.({
      task,budget:Math.max(512,Math.floor(budget/4)),include_memory:false,
    })?.catch(() => null),
  ]);
  const constraints = [];
  const sameSnapshot = examples && context.snapshot && examples.snapshot &&
    JSON.stringify(context.snapshot) === JSON.stringify(examples.snapshot);
  if (!examples) constraints.push("examples_unavailable");
  else if (!sameSnapshot) constraints.push("examples_snapshot_mismatch");
  else if (examples.partial || examples.truncated || examples.more) constraints.push("examples_partial");
  if (context.partial || context.truncated || context.more) constraints.push("context_partial");
  if (!context.snapshot) constraints.push("snapshot_unavailable");
  if (context.memory_status !== "ok") constraints.push("memory_unavailable");
  if (!context.definitions?.length) constraints.push("no_entry_points");
  const lanes = {
    entry_points:context.definitions,
    dependencies:context.dependencies,
    consumers:context.callers,
    memory:context.memory,
    similar_implementations:sameSnapshot ? examples.definitions : [],
    tests:context.tests,
    test_hints:context.test_hints,
    reference_hints:context.reference_hints,
  };
  const result = {snapshot:context.snapshot,semantic:context.semantic,partial:false,constraints};
  for (const lane of Object.keys(lanes)) result[lane] = [];
  // Reserve room for both local coverage flags while packing rows and excerpts.
  const fits = () => {
    const size = tokens({...result,partial:false,constraints:[...constraints,"budget_limit","snippet_limit"]});
    return size !== null && size <= budget;
  };
  if (!fits()) {
    delete result.snapshot;
    constraints.push("snapshot_omitted");
    if (!fits()) throw new Error("Unable to fit solve context within budget");
  }
  const snippets = [];
  let omitted = false, shortened = false;
  const entries = Object.entries(lanes);
  const count = Math.max(...entries.map(([, rows]) => rows?.length ?? 0));
  for (let index=0; index<count; index++) {
    for (const [lane, rows] of entries) {
      if (!rows?.[index]) continue;
      const {source,excerpt,...row} = rows[index];
      // Graph rows refer to the original definition index.
      if (lane === "entry_points" && result.entry_points.length !== index) {
        omitted = true;
        continue;
      }
      result[lane].push(row);
      if (!fits()) {
        result[lane].pop();
        omitted = true;
        continue;
      }
      for (const [field, text] of [["source",source],["excerpt",excerpt]])
        if (typeof text === "string" && text) snippets.push([row,field,text]);
    }
  }
  for (const lane of ["dependencies","consumers","tests","test_hints","reference_hints"]) {
    const rows = result[lane];
    result[lane] = rows.filter(row => !Number.isInteger(row.definition) ||
      row.definition < result.entry_points.length);
    omitted ||= result[lane].length !== rows.length;
  }
  const retained = new Set(Object.keys(lanes).flatMap(lane => result[lane]));
  for (const [row,field,text] of snippets) {
    if (!retained.has(row)) continue;
    row[field] = Array.from(text).slice(0,512).join("");
    shortened ||= row[field] !== text;
    if (!fits()) {
      delete row[field];
      shortened = true;
    }
  }
  if (omitted) constraints.push("budget_limit");
  if (shortened) constraints.push("snippet_limit");
  result.partial = constraints.length > 0;
  return result;
};
// Keep room for the test plan and other reads in the 24-call turn.
async function reviewPages(first, base, limit, expand) {
  const total=first.total_changes??first.changes?.length??0;
  const seen=new Set(), findings=[], gaps=new Map();
  const paths=new Set(), unindexed=new Set(), files=new Map(), pageGaps=new Map();
  const evidence=new Map();
  const counts=["total_changes","changed_path_count","unindexed_changed_path_count","coverage_gap_count"];
  const pageReasons=new Set();
  let page=first, scanned=0, pages=0, reason, partial=false, omittedPageGaps=0;
  let unresolved=false;
  while (true) {
    pages++;
    unresolved ||= page.review_precision?.unresolved !== false;
    scanned+=page.changes?.length??0;
    const paged = expand && page.next_cursor && page.pagination_only===true;
    partial ||= Boolean(page.ambiguous_symbols || (!paged && (page.partial || page.truncated)));
    findings.push(...(page.findings??[]));
    for (const path of page.changed_paths??[]) paths.add(path);
    for (const path of page.unindexed_changed_paths??[]) unindexed.add(path);
    for (const file of page.file_changes??[]) files.set(file.path,file);
    for (const file of page.file_evidence??[]) evidence.set(file.path,file);
    for (const gap of page.coverage_gaps??[]) gaps.set(JSON.stringify(gap),gap);
    for (const gap of page.page_gaps??[]) pageGaps.set(JSON.stringify(gap),gap);
    const pageGapDeficit=Math.max(0,(page.page_gap_count??0)-(page.page_gaps?.length??0));
    if (pageGapDeficit) {
      omittedPageGaps+=pageGapDeficit;
      reason="page_gap_limit";
    }
    if (page.partial_reason) pageReasons.add(page.partial_reason);
    if (page.ambiguous_symbols) pageReasons.add("ambiguous_symbols");
    const cursor=page.next_cursor;
    if (!cursor || !expand) break;
    if (seen.has(cursor) || ![page.changes,page.changed_paths,page.unindexed_changed_paths,page.coverage_gaps].some(a=>a?.length)) {
      reason="invalid_cursor";
      break;
    }
    if (pages>=18) {reason="page_limit";break;}
    seen.add(cursor);
    let next;
    try { next=await obj.review_change({base,limit,cursor}); }
    catch (error) {
      if (!/stale review cursor|review cursor outside/.test(String(error))) throw error;
      reason="snapshot_changed";
      break;
    }
    if (!first.snapshot || !first.repo_id || !first.base_revision ||
        first.repo_id!==next.repo_id || first.base_revision!==next.base_revision ||
        JSON.stringify(first.snapshot)!==JSON.stringify(next.snapshot) || counts.some(k=>first[k]!==next[k])) {
      reason="snapshot_changed";
      break;
    }
    page=next;
  }
  const actual=[scanned,paths.size,unindexed.size,gaps.size];
  const complete=!reason && !page.next_cursor && counts.every((k,i)=>first[k]==null || first[k]===actual[i]);
  for (const [key,gap] of pageGaps) gaps.set(key,gap);
  const allPaths=new Set([...paths,...unindexed]);
  const stats={total:allPaths.size,accounted:0,complete:false,added:0,deleted:0,binary:0,metadataOnly:0};
  for (const path of allPaths) {
    const row=evidence.get(path);
    if (row?.basis==="git_numstat") {
      if (row.added==null || row.deleted==null) stats.binary++;
      else { stats.added+=row.added; stats.deleted+=row.deleted; }
    } else if (row?.basis==="symlink") {
      stats.symlinks=(stats.symlinks??0)+1;
    } else if (row?.basis==="worktree_file") {
      if (row.binary) stats.binary++;
      else if (row.lines==null) stats.metadataOnly++;
    } else continue;
    stats.accounted++;
  }
  stats.complete=complete && stats.accounted===stats.total && !stats.metadataOnly;
  const {remaining_dynamic,unchanged_dynamic,unchanged_parser,reparsed}=first.site_coverage??{};
  const omitted={};
  for (const [i,key] of ["changes","paths","unindexedPaths","coverageGaps"].entries()) {
    omitted[key]=first[counts[i]]==null ? (complete && !partial && !gaps.size ? 0 : null) : Math.max(0,first[counts[i]]-actual[i]);
  }
  omitted.pageGaps=omittedPageGaps;
  const review_precision={critical_gaps:0,incidental_gaps:0,
    unresolved,complete:complete && !unresolved};
  for (const gap of gaps.values()) {
    if (gap.criticality==="incidental") review_precision.incidental_gaps++;
    else review_precision.critical_gaps++;
  }
  return {pageReasons,omitted,findings,review_precision,gaps:[...gaps.values()],fileChecks:[...files.values()],partial:partial||!complete||gaps.size>0,
    coverage:{scanned,total,pages,complete,reason,paths:paths.size,unindexed:unindexed.size,gaps:gaps.size,
      ...(first.file_evidence ? {files:stats} : {}),
      ...(first.site_coverage ? {sites:{unchanged_dynamic,unchanged_parser,reparsed,
        ...(remaining_dynamic!==undefined ? {remaining_dynamic} : {})}} : {})},
    next_cursor:reason && reason!=="page_limit"?null:page.next_cursor};
}
function reviewDiagnostics(scan, omittedFindings) {
  const counts=new Map();
  for (const gap of scan.gaps) {
    const code=gap?.code??"unclassified_gap";
    counts.set(code,(counts.get(code)??0)+1);
  }
  for (const code of scan.pageReasons) if (!counts.has(code)) counts.set(code,1);
  if (scan.coverage.unindexed && !counts.has("UNINDEXED_CHANGED_PATH"))
    counts.set("UNINDEXED_CHANGED_PATH",scan.coverage.unindexed);
  if (scan.omitted.pageGaps) counts.set("page_gap_limit",scan.omitted.pageGaps);
  if (scan.coverage.reason && !counts.has(scan.coverage.reason)) counts.set(scan.coverage.reason,1);
  if (!scan.coverage.complete && !scan.coverage.reason)
    counts.set(scan.next_cursor?"pagination_pending":"coverage_count_mismatch",1);
  if (scan.partial && !counts.size) counts.set("unexplained_partial",1);
  if (omittedFindings) counts.set("finding_limit",omittedFindings);

  const inspect="Inspect affected files and call sites directly.";
  const refresh="Refresh the index and rerun against a stable worktree.";
  const recommendations=new Map(Object.entries({
    AMBIGUOUS_CALLER:inspect, DYNAMIC_DISPATCH:inspect, ambiguous_symbols:inspect,
    EXCLUDED_PATH:"Inspect excluded paths directly or update index exclusions.",
    PARSER_ERROR_RANGE:"Inspect parser error ranges and reindex after fixing parse errors.",
    UNINDEXED_CHANGED_PATH:"Inspect unindexed paths directly and refresh the index.",
    STALE_PATH:refresh, snapshot_changed:refresh, invalid_cursor:refresh,
    NO_COMMITTED_BASELINE:"Use a base revision with a committed baseline.",
    page_limit:"Continue with review_change at the returned cursor using the same base and limit:50.",
    pagination_pending:"Continue with review_change using the returned cursor and the same base and limit.",
    RESULT_LIMIT:"Inspect the changed files directly or review a smaller change set.",
    INDEX_TRAVERSAL_TRUNCATED:"Review the affected paths in smaller groups and inspect callers directly.",
    page_gap_limit:"Inspect affected files directly for coverage gaps omitted by the page limit.",
    finding_limit:"Read the underlying review_change pages to inspect additional findings."
  }));
  const causes=[...counts.keys()].sort().map(code=>({
    code,count:counts.get(code),recommendation:recommendations.get(code)??inspect
  }));
  return {causes,omitted:{findings:omittedFindings,...scan.omitted},unresolved:scan.partial};
}
const runWorkflow = async (name, args = {}, options) => {
  switch (name) {
    case "prepare": {
      if (!args.task?.trim()) throw new Error("Expected task");
      const task = args.task.toLowerCase();
      const kind = /fix|error|crash|ошиб|исправ|пада/.test(task) ? "fix" :
        /review|ревью|проверь/.test(task) ? "review" :
        /refactor|рефактор/.test(task) ? "refactor" : "implementation";
      const query = {task:args.task,paths:args.paths,intelligence:true,
        budget:args.budget ?? (kind==="fix" ? 3200 : 2400),include_memory:args.includeMemory===true};
      const initial = await (options?.readContext ?? obj.context)(query);
      const context = options ? await options.prefetch(initial,query.budget) : initial;
      // The token-efficient profile keeps the worktree path but omits repo_id.
      const identity = context.repo_id || context.repo;
      const key = JSON.stringify([identity,context.repo,query]);
      const serialized = JSON.stringify(context);
      const prior = previousContext;
      previousContext = serialized.length <= 131072 ? {key,serialized} : undefined;
      if (args.delta && identity && prior?.key===key) {
        const old = JSON.parse(prior.serialized);
        const unchanged = ["definitions","dependencies","callers","test_hints","tests"].filter(k=>
          Array.isArray(context[k]) && context[k].length && JSON.stringify(context[k])===JSON.stringify(old[k]));
        const compact = {...context,unchangedSections:unchanged};
        for (const k of unchanged) delete compact[k];
        if (JSON.stringify(compact).length < serialized.length) return {kind,context:compact};
      }
      return {kind,context};
    }
    case "diagnose": {
      if (typeof args.log!=="string" || !args.log.trim()) throw new Error("Expected failure log");
      const counts = new Map();
      for (const line of args.log.split(/\r?\n/)) {
        if (!/error|failed|exception|panic|fatal|ошиб/i.test(line)) continue;
        const key = line.trim();
        counts.set(key,(counts.get(key)??0)+1);
      }
      const groups = Array.from(counts,([line,count])=>({line:line.slice(0,320),count}))
        .sort((a,b)=>b.count-a.count).slice(0,8);
      const diagnosis = await obj.diagnose_failure({log:args.log,budget:args.budget??2000,
        include_memory:args.includeMemory===true});
      const families = new Map();
      for (const [line,count] of counts) {
        const key=line.replace(/\x1b\[[\d;]*m/g,"").replace(/(\.[\w]+)(?::\d+(?::\d+)?|\(\d+,\d+\))/g,"$1");
        families.set(key,(families.get(key)??0)+count);
      }
      const patterns=Array.from(families,([message,count])=>({message:message.slice(0,320),count}))
        .sort((a,b)=>b.count-a.count).slice(0,8);
      return {groups,patterns,omittedPatterns:families.size-patterns.length,omittedGroups:counts.size-groups.length,diagnosis};
    }
    case "memory-audit": {
      const read = await obj.memory.recall({query:args.query,path:args.path,include_code:false,
        include_stale:true,budget:args.budget??4000});
      const rows = read.results ?? read.rows.map(row=>Object.fromEntries(read.cols.map((k,i)=>[k,row[i]])));
      const groups = new Map(), assertions = new Map(), staleIds = [];
      for (const row of rows) {
        if (row.freshness==="needs_review") staleIds.push(row.id);
        if (!row.fact || !row.id) continue;
        const key = JSON.stringify([row.memory_kind,row.privacy_tag,row.task_id,row.fact]);
        if (!groups.has(key)) groups.set(key,[]);
        groups.get(key).push(row.id);
        const pair=/^([\w.\/-]{1,80})\s*=\s*([^=\n]+)$/u.exec(row.fact);
        if (pair) {
          const subject=JSON.stringify([row.memory_kind,row.privacy_tag,row.task_id,row.path,pair[1]]);
          if (!assertions.has(subject)) assertions.set(subject,new Map());
          assertions.get(subject).set(pair[2].trim(),row.id);
        }
      }
      return {checked:rows.length,staleIds,duplicateIds:Array.from(groups.values()).filter(ids=>ids.length>1),
        possibleConflicts:Array.from(assertions.values()).filter(m=>m.size>1).map(m=>Array.from(m.values())),
        partial:Boolean(read.truncated || read.more || read.partial)};
    }
    case "triage": {
      const limit = args.limit ?? 12;
      if (!Number.isInteger(limit) || limit<1 || limit>32) throw new Error("Expected limit 1..32");
      const pageSize=args.expand===true?50:Math.max(12,limit);
      const r = await obj.review_change({base:args.base,limit:pageSize});
      const scan=await reviewPages(r,args.base,pageSize,args.expand===true);
      const findings = scan.findings;
      const unique = Array.from(new Map(findings.map(f=>[JSON.stringify(f),f])).values());
      const priority = f=>f.rule==="REMOVED_TARGET_RETAINED_CALL" ? 0 :
        ["CONTRACT_CHANGED","REMOVED_DEFINITION"].includes(f.rule) ? 1 :
        f.rule==="NO_TEST_HINT" ? 3 : 2;
      const items = unique.sort((a,b)=>priority(a)-priority(b)).slice(0,limit)
        .map(f=>({...f,verified:f.verified===true}));
      const omitted = unique.length-items.length;
      return {items,omitted,duplicates:findings.length-unique.length,gaps:scan.gaps,
        limitations:r.limitations,next_cursor:scan.next_cursor,snapshot:r.snapshot,coverage:scan.coverage,fileChecks:scan.fileChecks,
        partial:Boolean(omitted||scan.partial),review_precision:scan.review_precision,
        ...(options?.diagnostics ? {diagnostics:reviewDiagnostics(scan,omitted)} : {})};
    }
    case "verify": {
      let limit = args.limit ?? 12;
      let {review,tests} = await runWorkflow("review",{base:args.base,limit});
      while (args.expand===true && limit<50 &&
             (review.truncated || review.next_cursor || tests.truncated)) {
        limit = Math.min(50, Math.max(8,limit*2));
        const wider = await runWorkflow("review",{base:args.base,limit});
        if ([review,tests].some((old,i)=>{
          const current = i ? wider.tests : wider.review;
          return !old.snapshot || old.repo_id!==current.repo_id || old.base_revision!==current.base_revision ||
            JSON.stringify(old.snapshot)!==JSON.stringify(current.snapshot);
        })) return {status:"partial",executed:false,next:"refresh",reason:"snapshot_changed"};
        ({review,tests} = wider);
      }
      const changes = review.changes ?? [];
      const targets = changes.filter(c=>c.path && c.symbol && c.change!=="removed")
        .map(({path,symbol})=>({path,symbol}));
      const hasGaps = r=>r.partial || r.truncated || r.coverage_gaps?.length || r.next_cursor ||
        r.unindexed_changed_paths?.length || r.unindexed_changed_path_count || r.status==="partial" ||
        !r.snapshot || !r.repo_id || !r.base_revision;
      const gaps = hasGaps(review) || hasGaps(tests);
      const mismatch = review.repo_id!==tests.repo_id || review.base_revision!==tests.base_revision ||
        JSON.stringify(review.snapshot)!==JSON.stringify(tests.snapshot);
      const covered = new Set(targets.map(t=>t.path));
      const incomplete = gaps || mismatch || !targets.length || targets.length>8 ||
        review.changed_path_count>covered.size || review.total_changes>changes.length ||
        changes.length!==targets.length || (review.changed_paths??[]).some(path=>!covered.has(path)) ||
        new Set(targets.map(t=>JSON.stringify(t))).size!==targets.length;
      const scan=await reviewPages(review,args.base,limit,args.expand===true);
      const findings=[...new Map(scan.findings.map(f=>[JSON.stringify(f),f])).values()];
      const result = {limit,targets,snapshot:review.snapshot,tests:tests.tests??[],findings:findings.slice(0,limit),
        omittedFindings:Math.max(0,findings.length-limit),coverage:scan.coverage,next_cursor:scan.next_cursor,
        gaps:scan.gaps,testGaps:[...(tests.coverage_gaps??[]),...(tests.page_gaps??[])],fileChecks:scan.fileChecks,mismatch};
      if (!scan.coverage.complete) return {...result,status:"partial",executed:false,
        next:scan.next_cursor?"next-page":"refresh"};
      if (incomplete) return {...result,status:"partial",executed:false,next:"full-suite"};
      const check = await obj.verify_change({targets,run:args.run===true});
      if (args.run===true) {
        const after = await obj.review_change({base:args.base,limit});
        if (hasGaps(after) || after.repo_id!==review.repo_id || after.base_revision!==review.base_revision ||
            JSON.stringify(after.changes)!==JSON.stringify(changes) ||
            JSON.stringify(after.snapshot)!==JSON.stringify(review.snapshot))
          return {...result,status:"partial",check,next:"refresh"};
      }
      return {...result,status:check.status,check};
    }
    case "context":
      return obj.context({task:args.task,paths:args.paths,budget:args.budget ?? 2400,
                          include_memory:args.includeMemory === true});
    case "review": {
      const options = {base:args.base,limit:args.limit ?? 12};
      const [review,tests] = await Promise.all([obj.review_change(options),obj.generate_test_plan(options)]);
      const key = JSON.stringify([review.repo_id,review.base_revision,options]);
      const serialized = JSON.stringify({review,tests});
      const prior = previousReview;
      previousReview = serialized.length <= 131072 ? {key,serialized} : undefined;
      if (!args.delta || !review.repo_id || prior?.key !== key) return {review,tests};
      const old = JSON.parse(prior.serialized);
      const omitted = [];
      for (const [section,data] of Object.entries({review,tests})) {
        for (const field of ["changes","consumers","file_changes","file_evidence","findings","tests","cases","checks"]) {
          if (Array.isArray(data[field]) && data[field].length &&
              JSON.stringify(data[field]) === JSON.stringify(old[section][field])) {
            omitted.push(section+"."+field);
            delete data[field];
          }
        }
      }
      if (!omitted.length) return {review,tests};
      const delta = {review,tests,unchangedSections:omitted};
      return JSON.stringify(delta).length < serialized.length ? delta : JSON.parse(serialized);
    }
    case "tests": return obj.generate_test_plan({base:args.base,limit:args.limit ?? 12});
    case "resume":
      if (!args.task_id) throw new Error("Expected task_id");
      return obj.memory.recall({task_id:args.task_id,memory_kind:"working",include_code:false,budget:args.budget ?? 3000});
    case "checkpoint": {
      if (!args.task_id || !args.fact || !args.source_ref || args.confirm !== true)
        throw new Error("Explicit checkpoint data and confirmation required");
      const {confirm,...record} = args;
      const response = await obj.memory.record({...record,memory_kind:"working"});
      const saved = response.record ?? response;
      const read = await runWorkflow("resume",{task_id:args.task_id,budget:6000});
      const rows = read.results ?? read.rows.map(row => Object.fromEntries(read.cols.map((k,i) => [k,row[i]])));
      const verified = !read.truncated && rows.some(row =>
        Object.entries({id:saved.id,version:saved.version,fact:record.fact,source_ref:record.source_ref})
          .every(([key,v]) => v !== undefined && row[key] === v));
      return {id:saved.id,version:saved.version,verified};
    }
    case "transport": {
      const w = obj.desktop.app("com.apple.logic10").window(args.id);
      return w.readParameters({scope:"toolbar",names:args.names ?? ["Play","Record","bar","beat"],playback:true});
    }
    case "vocal-check": {
      if (args.authorizeAudio !== true) throw new Error("Explicit app audio authorization required");
      const app = obj.desktop.app("com.apple.logic10");
      const windows = (await app.run([["windows"]])).windows;
      if (windows.length !== 1 || windows[0].id !== args.id ||
          !args.title || windows[0].title !== args.title) throw new Error("Expected one confirmed Logic window");
      const state = await runWorkflow("transport",{id:args.id});
      if (state.Play !== 1 || state.Record !== 0) throw new Error("Expected playback without recording");
      const metrics = await app.window(args.id).analyzeAudio({ms:args.ms ?? 2000});
      return {scope:"app-output",metrics};
    }
    default: throw new Error("Unknown workflow");
  }
};
obj.workflow = Object.freeze({
  run:runWorkflow, tokens,
  pack(value) {
    const counts = new Map();
    const raw = JSON.stringify(value,(k,v)=>{
      if (k==="$ref") throw new Error("Reserved $ref key");
      if (typeof v==="string" && v.length>=24) counts.set(v,(counts.get(v)??0)+1);
      return v;
    });
    if (!raw || raw.length>262144) throw new Error("Expected JSON up to 262144 characters");
    const dictionary = Array.from(counts.keys()).filter(s=>counts.get(s)>1);
    const ids = new Map(dictionary.map((s,i)=>[s,i]));
    const data = JSON.parse(raw,(k,v)=>ids.has(v)?{$ref:ids.get(v)}:v);
    const packed = {dictionary,data};
    const original = tokens(raw), compressed = tokens(packed);
    return (original!=null && compressed!=null ? compressed<original : JSON.stringify(packed).length<raw.length)
      ? packed : {dictionary:[],data:value};
  },
  async measure(method, args = {}) {
    if (!METHODS.includes(method) || DESCRIBE_MAP[method]?.effect !== false)
      throw new Error("Expected read-only method");
    const result = await obj[method](args);
    return {method, requestTokens:tokens(args), resultTokens:tokens(result), result};
  }
});

const optimizedRequest = createRequestOptimizer();
// Keep only bounded fingerprints on this worktree proxy. Every read still runs.
const contextManifests = new Map();
obj.task = Object.freeze({
  prepare({intent,paths,base,budget=2400,includeMemory=false,maxTokens,optimize=true,known,contextKey,sourceBudget=Math.floor(budget/3)}) {
    if (!repoOverride) throw new Error("Bind a worktree with cgrx.at(repo).task.prepare");
    if (!intent?.trim()) throw new Error("Expected intent");
    if (maxTokens!==undefined && (!Number.isSafeInteger(maxTokens)||maxTokens<1))
      throw new Error("Expected positive maxTokens");
    let remaining=maxTokens;
    const query = {task:intent,paths,include_memory:includeMemory===true};
    const allocation=()=>Math.min(budget,remaining??budget);
    const steps = [];
    const usage = createTaskUsage();
    if (!Number.isSafeInteger(sourceBudget) || sourceBudget<0) throw new Error("Expected nonnegative sourceBudget");
    const focus=createFocus(intent,paths);
    if (contextKey!==undefined && (typeof contextKey!=="string" || !contextKey.trim() || contextKey.length>128))
      throw new Error("Expected short nonempty contextKey");
    const optimizer = optimizerFor(known===undefined ? contextManifests.get(contextKey) : known,focus,sourceBudget);
    const references = new Map();
    let paused=false, busy=false;
    function checkReady() {
      if (paused || busy) throw new Error(paused?"Task paused":"Task busy");
      if (remaining===0) throw new Error("Task token budget exhausted");
    }
    function account(value,name,compact) {
      const packet=compact ? optimizer.encode(value,name,remaining) : {out:value,size:tokens(value)};
      if (compact && contextKey!==undefined) {
        const manifest=optimizer.known();
        contextManifests.delete(contextKey);
        contextManifests.set(contextKey,manifest);
        if (contextManifests.size>8) contextManifests.delete(contextManifests.keys().next().value);
      }
      if (remaining!==undefined) remaining=Math.max(0,remaining-(packet.size??remaining));
      return packet;
    }
    async function step(name, perform, label=name) {
      checkReady();
      busy=true;
      try {
        const result=await perform();
        const data=result?.context??result??{};
        const partial = !!(data.partial || data.truncated || data.more || data.status==="partial");
        const {out,size}=account(result,label,optimize===true);
        steps.push({name,status:partial?"partial":data.status??"returned",tokens:size});
        return out;
      } catch (error) {
        steps.push({name,status:"error"});
        throw error;
      } finally { busy=false; }
    }
    const pipeline=["analyze","plan","test","review","verify"];
    async function lookup(task_id,memory_kind) {
      const read=await obj.memory.recall({task_id,memory_kind,include_code:false,budget:6000});
      const rows=read.results??read.rows.map(row=>Object.fromEntries(read.cols.map((k,i)=>[k,row[i]])));
      if (read.truncated || rows.length>1) throw new Error("Ambiguous task record");
      return rows[0];
    }
    async function persist(old,record,reason) {
      const response=old ? await obj.memory.update({id:old.id,expected_version:old.version,reason,record})
        : await obj.memory.record(record);
      const saved=response.record??response;
      const check=await lookup(record.task_id,record.memory_kind);
      const verified=!!check && check.id===saved.id && check.version===saved.version &&
        check.fact===record.fact && check.source_ref===record.source_ref && check.confidence===record.confidence;
      return {id:saved.id,version:saved.version,confidence:record.confidence,verified};
    }
    async function session(key,write) {
      if (busy || typeof key!=="string" || !key.trim() || key.length>128) throw new Error("Expected idle task and short key");
      busy=true;
      try {
        const task_id="session-"+fingerprint(JSON.stringify([repoOverride,key]));
        const previous=await lookup(task_id,"working");
        const identity=fingerprint(JSON.stringify([intent,paths,base,maxTokens]));
        if (!write && !previous) return {status:"missing"};
        const review=await obj.review_change({base,limit:1});
        const snap=review.snapshot;
        if (!snap?.working_tree_digest || !snap.repo_revision || !review.base_revision)
          throw new Error("Missing snapshot");
        const source_ref="task-v1-"+fingerprint(JSON.stringify([identity,review.base_revision,snap.repo_revision,snap.working_tree_digest]));
        if (write) {
          const fact=JSON.stringify({remaining,steps:steps.slice(-32)});
          return await persist(previous,{task_id,memory_kind:"working",source_kind:"tool",source_ref,
            confidence:1000,fact},"Checkpoint progress");
        }
        if (previous.source_ref!==source_ref) return {status:"stale"};
        if (steps.length) throw new Error("Restore into a fresh task");
        const data=JSON.parse(previous.fact);
        if (!Array.isArray(data.steps) || data.steps.length>32 ||
            data.steps.some(s=>typeof s?.name!=="string" || typeof s.status!=="string" ||
              (s.tokens!==undefined && (!Number.isSafeInteger(s.tokens)||s.tokens<0))) ||
            (maxTokens!==undefined && (!Number.isSafeInteger(data.remaining)||data.remaining<0||data.remaining>maxTokens)))
          throw new Error("Invalid task checkpoint");
        steps.push(...data.steps.map(({name,status,tokens})=>({name,status,tokens})));
        if (maxTokens!==undefined) remaining=data.remaining;
        return {status:"restored",steps:steps.length,version:previous.version};
      } finally {busy=false;}
    }
    const job=Object.freeze({
      analyze:()=>step("analyze",()=>runWorkflow("prepare",{task:intent,paths,budget:allocation(),includeMemory},
        optimize===true ? {
          readContext:query=>optimizedRequest("context",query,false,optimizer.stats),
          prefetch:(context,requested)=>focus.prefetch(context,requested,Math.floor(Math.min(sourceBudget,requested)/3))
        } : undefined)),
      plan:()=>step("plan",()=>obj.prepare_change_plan({...query,budget:allocation()})),
      edit:edits=>step("edit-preview",()=>obj.prepare_edit_bundle({...query,budget:allocation(),edits})),
      test:()=>step("test-plan",()=>runWorkflow("tests",{base})),
      review:()=>step("review",()=>runWorkflow("triage",{base,expand:true},{diagnostics:true})),
      verify:async ({run=false,confirm=false,remember=false}={})=>{
        if (run===true && confirm!==true) throw new Error("Expected confirm:true before execution");
        return step("verify",async()=>{
          const result=await runWorkflow("verify",{base,limit:50,run,expand:true});
          if (run===true && remember===true && result.status==="verified") {
            const event_id="verify-"+Date.now()+"-"+steps.length;
            try {
              const response=await obj.memory.record({memory_kind:"episodic",source_kind:"tool",confidence:950,event_id,
                fact:"Configured verification passed for "+JSON.stringify(result.targets),
                source_ref:"verify_change "+JSON.stringify(result.snapshot)});
              const saved=response.record??response;
              result.memory={id:saved.id,version:saved.version,event_id};
            } catch (error) {
              result.memory={event_id,error:String(error),next:"recall-before-retry"};
            }
          }
          return result;
        });
      },
      async run({stages=pipeline,run=false,confirm=false,editId}={}) {
        if (run===true && confirm!==true) throw new Error("Expected confirm:true before execution");
        if (!Array.isArray(stages) || !stages.length || stages.some((s,i)=>
            !pipeline.includes(s) || (i && pipeline.indexOf(stages[i-1])>=pipeline.indexOf(s))))
          throw new Error("Invalid stage order");
        const order=[...stages], start=steps.length;
        const failed=["error","failed","stale","blocked","incomplete"];
        const result={};
        let applied=false, verified=false, stage, failure;
        if (editId!==undefined && (!editId || typeof editId!=="string" || run!==true ||
            order[order.length-1]!=="verify")) throw new Error("Edits require execution and verification");
        checkReady();
        try {
          for (const name of order) {
            stage=name;
            if (paused || remaining===0) {result.status="paused";result.next=name;break;}
            if (editId && !applied && !["analyze","plan"].includes(name)) {
              stage="apply";
              busy=true;
              try {
                result.edit=await obj.edit_apply({id:editId,confirm:true,require_rollback:true});
                if (result.edit.state!=="applied") throw new Error("Edit was not applied");
                applied=true;
              } finally {busy=false;}
              stage=name;
            }
            if (name==="verify") {
              await step("verify",async()=>{
                // Paginated review exceeds verify's eight-target limit.
                const report=await runWorkflow("verify",{base,limit:50,run,expand:!(order.includes("review") || editId)});
                const check=report.check;
                const rows=check?.results??[];
                if (check) result.check={status:check.status,
                  executed:check.executed??(rows.some(row=>row.executed===true) || undefined)};
                if (report.status!=="verified" && report.status!=="preview") {
                  const expected=run===true?"verified":"preview";
                  const targets=rows.filter(row=>row.status!==expected).slice(0,8).map(row=>({
                    status:row.status,path:row.path?.slice(0,240),symbol:row.symbol?.slice(0,120)
                  }));
                  result.diagnosis={stage,status:report.status,next:report.next,reason:report.reason,targets};
                }
                return report;
              });
            } else if (name==="review" && optimize===true) {
              await step("review",async()=>{
                const r=await runWorkflow("triage",{base,expand:!editId},{diagnostics:true});
                result.review={partial:r.partial,findings:r.items.length,omitted:r.omitted,
                  causes:r.diagnostics.causes.map(c=>[c.code,c.count]),
                  coverage:r.coverage,review_precision:r.review_precision,next_cursor:r.next_cursor};
                return result.review;
              });
            } else if (name==="review" && editId)
              await step("review",()=>runWorkflow("triage",{base,expand:false}));
            else await job[name]();
            const last=steps[steps.length-1];
            result.status=last.status;
            if (failed.includes(last.status)) {
              result.diagnosis??={stage,status:last.status};
              break;
            }
            verified=name==="verify" && last.status==="verified";
          }
          result.steps=steps.slice(start).map(s=>({...s}));
          if (result.steps.some(s=>s.status==="partial") && !failed.includes(result.status) && !result.next)
            result.status="partial";
        } catch (error) {
          failure={error};
          result.status="error";
          result.diagnosis={stage,status:"error"};
          result.steps=steps.slice(start).map(s=>({...s}));
        } finally {
          if (applied && !verified) {
            busy=true;
            try {
              const rollback=await obj.edit_rollback({id:editId,confirm:true});
              if (rollback.state!=="rolled_back") throw new Error("Rollback not confirmed");
              result.edit=rollback;
              result.recovery={status:"rolled_back"};
            } catch {
              result.diagnosis??={stage,status:result.status,next:result.next};
              result.status="blocked";
              result.recovery={status:"rollback_unconfirmed"};
            } finally {busy=false;}
          }
        }
        // Preserve the rejection contract, including native error codes.
        if (failure) {
          const {error}=failure;
          if (error instanceof Error && Object.isExtensible(error))
            Object.assign(error,{diagnosis:result.diagnosis,recovery:result.recovery});
          throw error;
        }
        return result;
      },
      async save({key,confirm}={}) {
        if (confirm!==true) throw new Error("Expected confirm:true for task checkpoint");
        return session(key,true);
      },
      restore:({key}={})=>session(key,false),
      async learn({path,fact,helpful,confirm}={}) {
        if (confirm!==true || typeof helpful!=="boolean" || typeof path!=="string" || !path ||
            typeof fact!=="string" || !fact.trim()) throw new Error("Expected path, fact, helpful and confirm:true");
        if (busy) throw new Error("Task busy");
        busy=true;
        try {
          fact=fact.trim();
          const task_id="lesson-"+fingerprint(JSON.stringify([path,fact]));
          const previous=await lookup(task_id,"semantic");
          const source_ref=helpful?"task-feedback:helpful":"task-feedback:incorrect";
          if (previous?.source_ref===source_ref) return {status:"duplicate",id:previous.id,
            version:previous.version,confidence:previous.confidence};
          const confidence=helpful?850:100;
          return await persist(previous,{task_id,memory_kind:"semantic",source_kind:"code",path,
            fact,source_ref,confidence},"Task feedback");
        } finally {busy=false;}
      },
      pause(){paused=true;},
      resume(){paused=false;},
      async call(method,args={},{fresh=false}={}){
        const target=ALIAS_TO_CANON[method]??method;
        if (!METHODS.includes(target) || DESCRIBE_MAP[target]?.effect!==false)
          throw new Error("Expected read-only method");
        return step(target,()=>optimize===true ? optimizedRequest(target,args,fresh,optimizer.stats) : obj[target](args),
          fingerprint(JSON.stringify([target,args])));
      },
      emit(value,label="emit"){
        checkReady();
        if (typeof label!=="string" || label.length>128) throw new Error("Expected short label");
        return account(value,label,true).out;
      },
      read:optimizer.read,
      feedback:focus.feedback,
      resolve:optimizer.resolve,
      known:optimizer.known,
      pack(value,{reset=false}={}){
        const raw=JSON.stringify(value,(key,v)=>{
          if (key==="$ref") throw new Error("Reserved $ref key");
          return v;
        });
        if (!raw || raw.length>262144) throw new Error("Expected JSON up to 262144 characters");
        if (reset) references.clear();
        const offset=references.size, add=[];
        const data=JSON.parse(raw,(key,v)=>{
          if (typeof v!=="string" || v.length<32 || v.length>512) return v;
          if (!references.has(v) && references.size<512) {
            references.set(v,references.size);
            add.push(v);
          }
          return references.has(v)?{$ref:references.get(v)}:v;
        });
        return {offset,add,data};
      },
      usage:usage.record,
      importUsage:usage.importUsage,
      summary:()=>({repo:repoOverride,paused,busy,remaining,steps:steps.map(s=>({...s})),
        references:references.size,optimizer:{...optimizer.stats},...usage.summary()})
    });
    return job;
  }
});
