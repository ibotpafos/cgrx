// Task-local storage. Only digests leave this task when explicitly requested.
const fingerprint = globalThis.__cgrx_digest;
function optimizerFor(known,focus,sourceBudget) {
  if (known!==undefined && (known?.repo!==repoOverride || !Array.isArray(known.hashes) ||
      known.hashes.length>128 || !Array.from(known.hashes).every(h=>typeof h==="string" && /^[a-f0-9]{64}$/.test(h))))
    throw new Error("Expected a known-result manifest from this worktree");
  const peer = new Set(known?.hashes);
  const byHash = new Map(), byId = new Map();
  const pages = new Map(), deltaBases = new Map();
  const snippets = new Map();
  const stats = {raw:0,sent:0,saved:0,duplicates:0,repeatCalls:0,peerHits:0,linked:0,unmeasured:0,requestsReused:0,
    columnSaved:0,deltaSaved:0,diagnosticSaved:0,budgetDeferrals:0,budgetOverrun:0};
  const storageLimit=524288;
  let next=1, stored=0;
  function read(key) {
    const entry=byId.get(key)??byHash.get(key);
    if (!entry) throw new Error("Unknown or expired result");
    return JSON.parse(entry.raw);
  }
  function resolve(link) {
    const match=typeof link==="string" && /^@(\d+)\.([dc]?)(\d+)$/.exec(link);
    if (!match) throw new Error("Expected @result.row");
    const value=read(Number(match[1]));
    const index=Number(match[3]);
    if (match[2]) {
      const item=match[2]==="d"?value.context?.definitions?.[index]:value.candidates?.[index];
      if (!item) throw new Error("Unknown context row");
      return item;
    }
    const {cols,rows}=value;
    const row=rows?.[index];
    if (!Array.isArray(row) || !Array.isArray(cols) || row.length!==cols.length)
      throw new Error("Unknown result row");
    return Object.fromEntries(cols.map((key,i)=>[key,row[i]]));
  }
  function encode(value,label,remaining) {
    let unsafe=false, reserved=false, omitted=false;
    const meta=Object.create(null);
    const raw=JSON.stringify(value,function(key,v){
      if (key==="$ref") reserved=true;
      if (/^omitted(?:_|[A-Z]|$)/.test(key) && v) omitted=true;
      if (this===value && ["partial","truncated","more","page","next_cursor","gaps","coverage_gaps",
          "testGaps","limitations","next_action","partial_reason","reasons","memory","executed"].includes(key)) {
        meta[key]=v;
        return v;
      }
      if ((["partial","truncated","more","next_cursor","error","overBudget"].includes(key) && v) ||
          (["warnings","errors","gaps","coverage_gaps","findings","issues","testGaps"].includes(key) &&
            (Array.isArray(v)?v.length:v)) || (key==="ok" && v===false) ||
          (key==="status" && !["ok","passed","verified","success","returned"].includes(v))) unsafe=true;
      return v;
    });
    if (raw===undefined) throw new Error("Expected JSON result");
    const peerSafe = !omitted && !unsafe && !meta.partial && !meta.truncated && !meta.more && !meta.page &&
      !meta.next_cursor && !meta.gaps?.length && !meta.coverage_gaps?.length && !meta.testGaps?.length &&
      !meta.partial_reason && !meta.reasons?.length && !meta.limitations?.length && !meta.memory && !meta.executed;
    const size=tokens(raw);
    if (size===null) {
      stats.unmeasured++;
      return {out:value,size:null};
    }
    stats.raw+=size;
    let out=value, sent=size;
    let columnSaved=0, deltaSaved=0, diagnosticSaved=0;
    function offer(packet) {
      const cost=tokens(packet);
      if (cost===null || cost>=sent) return false;
      out=packet;
      sent=cost;
      return true;
    }
    const definitions=label==="analyze" && value?.context?.definitions;
    const items=definitions || (label==="plan" && value?.candidates);
    const contextRows=Array.isArray(items) && !Object.hasOwn(value,"id");
    const report=label==="verify" && value?.status==="partial" && !Object.hasOwn(value,"id");
    const local=[value?.repo,value?.context?.repo].every(repo=>repo===undefined || repo===repoOverride);
    if (local && !Object.hasOwn(value??{},"id") && raw.length<=storageLimit && ((!unsafe && !omitted) || contextRows || report) && (size>=32 || size>remaining)) {
      const hash=fingerprint(JSON.stringify(repoOverride)+"\n"+raw);
      let entry=byHash.get(hash);
      if (entry) {
        stats.duplicates++;
        if (entry.labels.has(label)) stats.repeatCalls++;
        if (entry.labels.size<16) entry.labels.add(label);
        if (!unsafe && !omitted && !contextRows) offer(peerSafe && peer.has(hash)?{peer:hash,...meta}:{same:entry.id,...meta});
      } else {
        const id=next++;
        while (byHash.size>=128 || stored+raw.length>storageLimit) {
          const oldest=byHash.values().next().value;
          for (const key of oldest.snippets??[]) {
            if (snippets.get(key)?.id===oldest.id) snippets.delete(key);
          }
          if (pages.get(oldest.label)===oldest.id) pages.delete(oldest.label);
          if (deltaBases.get(oldest.label)===oldest.id) deltaBases.delete(oldest.label);
          byHash.delete(oldest.hash);
          byId.delete(oldest.id);
          stored-=oldest.raw.length;
        }
        entry={id,hash,raw,label,labels:new Set([label])};
        byHash.set(hash,entry);
        byId.set(id,entry);
        stored+=raw.length;
        if (peerSafe && peer.has(hash)) offer({peer:hash,...meta});
        if (report) {
          const compact={...value,id};
          const fileChecksFrom=packDiagnosticChecks(value);
          if (fileChecksFrom) {
            compact.fileChecksFrom=fileChecksFrom.packet;
            delete compact.fileChecks;
          }
          if (value.gaps?.length && JSON.stringify(value.gaps)===JSON.stringify(value.testGaps)) {
            delete compact.testGaps;
            compact.testGapsFrom="gaps";
          }
          if (size>1200 && !Object.hasOwn(value,"groups")) {
            const groups={};
            for (const [field,key] of [["gaps","code"],["testGaps","code"],["fileChecks","kind"],["findings","rule"]]) {
              const rows=compact[field];
              if (!Array.isArray(rows) || rows.length<=8 || !rows.every(row=>typeof row?.[key]==="string")) continue;
              const buckets=new Map();
              for (const row of rows) {
                const group=JSON.stringify([row[key],row.severity,row.verification_status]);
                if (!buckets.has(group)) buckets.set(group,{count:0,example:row});
                buckets.get(group).count++;
              }
              groups[field]=Array.from(buckets.values());
              delete compact[field];
            }
            if (Object.keys(groups).length) compact.groups=groups;
          }
          if (value.targets?.length && value.targets.every(t=>t.path && t.symbol && Object.keys(t).length===2)) {
            const files=new Map();
            for (const {path,symbol} of value.targets) {
              if (!files.has(path)) files.set(path,[]);
              files.get(path).push(symbol);
            }
            compact.targetsByFile=Array.from(files);
            delete compact.targets;
          }
          if (offer(compact)) diagnosticSaved=fileChecksFrom?.saved??0;
        }
        if (!unsafe && !omitted && ["passed","verified","success"].includes(value?.status)) offer({id,status:value.status,...meta});
        if (!omitted && Array.isArray(value?.rows) && Array.isArray(value.cols)) {
          const base=pages.get(label);
          if (byId.has(base)) {
            const previous=read(base);
            if (JSON.stringify(previous.cols)===JSON.stringify(value.cols)) {
              const changes=[];
              value.rows.forEach((row,i)=>{
                if (JSON.stringify(previous.rows[i])!==JSON.stringify(row)) changes.push([i,row]);
              });
              const {rows,cols,...rest}=value;
              for (const key of Object.keys(meta)) delete rest[key];
              offer({id,base,length:rows.length,changes,rest,...meta});
            }
          }
          const column=value.cols.indexOf("symbol_ref");
          if (column>=0 && !Object.hasOwn(value,"id") && value.rows.length &&
              value.rows.every(row=>Array.isArray(row) && row.length===value.cols.length &&
                typeof row[column]==="string" && row[column].startsWith("cgrxs2."))) {
            const rows=value.rows.map((row,i)=>{
              const copy=row.slice();
              copy[column]="@"+id+"."+i;
              return copy;
            });
            offer({...value,id,rows});
          }
          pages.set(label,id);
        }
        if (!unsafe && !contextRows && out===value && value && typeof value==="object") {
          const tables=[];
          const data=JSON.parse(raw,(key,v)=>{
            if (!Array.isArray(v) || v.length<3 || !v[0] || typeof v[0]!=="object" || Array.isArray(v[0])) return v;
            const cols=Object.keys(v[0]);
            if (!cols.length || !v.every(row=>row && typeof row==="object" && !Array.isArray(row) &&
                Object.keys(row).length===cols.length && cols.every(k=>Object.hasOwn(row,k)))) return v;
            const rows=v.map(row=>cols.map(k=>row[k]));
            return {$table:tables.push([cols,rows])-1};
          });
          if (tables.length && !raw.includes('"$table":')) offer({id,data,tables,...meta});
          if (!reserved) {
            const packed=obj.workflow.pack(value);
            if (packed.dictionary.length) offer({id,...packed,...meta});
          }
        }
      }
      if (!unsafe && (out===value || (!out.same && !out.peer)) &&
          Array.isArray(value?.cols) && Array.isArray(value.rows) &&
          !Object.hasOwn(value,"id") && !Object.hasOwn(value,"rowsFrom")) {
        const {rows,cols,...rest}=JSON.parse(raw);
        const packed=packResultColumns(cols,rows);
        const previous=sent;
        if (packed && offer({id:entry.id,cols,rowsFrom:packed,...rest})) columnSaved=previous-sent;
      }
      if (peerSafe && !contextRows && value && !Array.isArray(value) && typeof value==="object" &&
          !["id","base","delta","rows"].some(key=>Object.hasOwn(value,key))) {
        const base=deltaBases.get(label);
        if (base!==entry.id && byId.has(base) && out.same===undefined && out.peer===undefined) {
          const before=read(base), after=JSON.parse(raw);
          const sameIdentity=[["repo"],["at"],["snapshot"],["context","repo"],["context","at"],["context","snapshot"]]
            .every(path=>JSON.stringify(path.reduce((v,key)=>v?.[key],before))===
              JSON.stringify(path.reduce((v,key)=>v?.[key],after)));
          const delta=sameIdentity && diffResult(before,after);
          const previous=sent;
          if (delta?.length && offer({id:entry.id,base,delta,...meta})) deltaSaved=previous-sent;
        }
        // Only the owning label can register the base so eviction clears it in constant time.
        if (entry.label===label) deltaBases.set(label,entry.id);
      }
      if (contextRows) {
        const id=entry.id;
        const allowance=Math.min(sourceBudget,remaining??sourceBudget);
        const prefetched=value.context?.prefetched;
        const used=prefetched ? tokens(prefetched)??allowance : 0;
        const selected=new Set(focus.rank(items,Math.max(0,allowance-used)));
        const rows=items.map((row,i)=>{
          if (typeof row?.source!=="string" || typeof row.symbol_ref!=="string" || !row.symbol_ref.startsWith("cgrxs2.")) return row;
          const link="@"+id+"."+(definitions?"d":"c")+i;
          const key=fingerprint(JSON.stringify([row.path,row.symbol,row.start,row.symbol_ref,row.source]));
          const compact={...row,symbol_ref:link};
          delete compact.file_blake3;
          const seen=snippets.get(key);
          if (seen && seen.id!==id) {
            compact.sourceFrom=seen.link;
            delete compact.source;
          } else if (!selected.has(i)) {
            compact.deferred=true;
            delete compact.source;
          }
          if (!compact.deferred && !seen && snippets.size<1024) {
            snippets.set(key,{id,link});
            (entry.snippets??=[]).push(key);
          }
          return compact;
        });
        offer(definitions?{...value,id,context:{...value.context,definitions:rows}}:{...value,id,candidates:rows});
      }
      if (!unsafe && !omitted && sent>remaining) {
        const deferred={id:entry.id,overBudget:true,...meta};
        const cost=tokens(deferred);
        if (cost!==null) {
          out=deferred;
          sent=cost;
          columnSaved=deltaSaved=0;
          stats.budgetDeferrals++;
        }
      }
      stats.columnSaved+=columnSaved;
      stats.deltaSaved+=deltaSaved;
      stats.diagnosticSaved+=diagnosticSaved;
      if (out!==value && out.peer) stats.peerHits++;
      if (out!==value && out.rows) stats.linked+=out.rows.length;
    }
    stats.sent+=sent;
    stats.saved=stats.raw-stats.sent;
    if (sent>remaining) stats.budgetOverrun+=sent-remaining;
    return {out,size:sent};
  }
  return {read,resolve,encode,stats,known:()=>({repo:repoOverride,hashes:Array.from(byHash.keys())})};
}

function packDiagnosticChecks(value) {
  const {fileChecks}=value;
  if (!Array.isArray(fileChecks) || Object.hasOwn(value,"fileChecksFrom")) return;
  const cols=Object.keys(fileChecks[0]??{});
  if (!cols.some(key=>!["path","kind","verification_status","severity"].includes(key)) ||
      !fileChecks.every(row=>row && typeof row==="object" && !Array.isArray(row) &&
        Object.keys(row).length===cols.length &&
        cols.every(key=>Object.hasOwn(row,key)))) return;
  const packed=packResultColumns(cols,fileChecks.map(row=>cols.map(key=>row[key])));
  if (!packed) return;
  const packet={cols,...packed};
  const raw=tokens({fileChecks}), size=tokens({fileChecksFrom:packet});
  if (raw!==null && size!==null && size<raw) return {packet,saved:raw-size};
}

// An edit is [path, value] for a set or [path] for a deletion.
function diffResult(before,after) {
  const edits=[];
  let visited=0;
  // shortcut: skip large or scattered diffs until candidate measurement has a shared work budget.
  function visit(old,value,path) {
    if (++visited>16384 || edits.length>=64) return false;
    if (old===value) return true;
    if (old && value && typeof old==="object" && typeof value==="object" &&
        Array.isArray(old)===Array.isArray(value) && old.length===value.length && path.length<16) {
      const keys=Array.isArray(value)?value.keys():new Set([...Object.keys(old),...Object.keys(value)]);
      for (const key of keys) {
        if (key==="__proto__" || key==="constructor" || key==="prototype") return false;
        const child=[...path,key];
        if (!Object.hasOwn(value,key)) edits.push([child]);
        else if (!visit(Object.hasOwn(old,key)?old[key]:undefined,value[key],child)) return false;
        if (edits.length>=64) return false;
      }
    } else {
      edits.push([path,value]);
    }
    return true;
  }
  if (visit(before,after,[])) return edits;
}

function packResultColumns(cols,rows) {
  // shortcut: skip tables wider than 64 columns until candidate measurement has a shared work budget.
  if (!Array.isArray(cols) || cols.length>64 || !Array.isArray(rows) || rows.length<3 ||
      !rows.every(row=>Array.isArray(row) && row.length===cols.length)) return;
  const columns=[], packed=rows.map(row=>row.slice());
  for (let column=0;column<cols.length;column++) {
    const values=rows.map(row=>row[column]);
    if (!values.every(value=>typeof value==="string")) continue;
    const dictionary=Array.from(new Set(values));
    if (dictionary.length===values.length) continue;
    const indices=new Map(dictionary.map((value,index)=>[value,index]));
    const encoded=values.map(value=>indices.get(value));
    const original=tokens(values), estimate=tokens([column,dictionary,encoded]);
    if (original===null || estimate===null || estimate>=original) continue;
    columns.push([column,dictionary]);
    encoded.forEach((value,index)=>{packed[index][column]=value;});
  }
  if (columns.length) return {columns,rows:packed};
}

// Share identical reads only within this repository proxy.
function createRequestOptimizer() {
  const pending = new Map(), saved = new Map();
  const methods = new Set(["search_graph","get_outline"]);
  // shortcut: skip replay for watched repositories until the host exposes an immutable request key.
  let watched = false;
  function complete(value) {
    return value?.repo === repoOverride && typeof value.at === "string" &&
      !value.partial && !value.more && !value.truncated && !value.next_cursor &&
      !value.page && !value.gaps?.length && !value.coverage_gaps?.length &&
      !value.errors?.length && !value.warnings?.length && !value.error && !value.llm_used &&
      value.ok !== false && (value.status === undefined || value.status === "ok");
  }
  async function request(target,args,fresh,stats) {
    const graph = methods.has(target);
    const context = target==="context" && args?.include_memory===false;
    if ((!graph && !context) || args?.cursor || args?.page || args?.offset || args?.include_body)
      return obj[target](args);
    const wire = JSON.stringify(args);
    if (!wire || wire.length > 8192) return obj[target](args);
    const key = target+"\n"+wire;
    if (!fresh && pending.has(key)) {
      stats.requestsReused++;
      return JSON.parse(await pending.get(key));
    }
    const prior = saved.get(key);
    saved.delete(key);
    async function read() {
      if (!fresh && prior && !watched) {
        const status = await obj.status({brief:true}).catch(()=>null);
        if (status?.freshness === "WATCHED" && status.repo === repoOverride) {
          watched=true;
          saved.clear();
        }
        if (status?.freshness === "PINNED" && status.repo === repoOverride &&
            status.at === prior.at && Array.isArray(status.changed) && status.changed.length === 0 &&
            !status.more && !status.partial && !status.truncated && !status.error) {
          stats.requestsReused++;
          return prior.raw;
        }
      }
      return JSON.stringify(await obj[target](JSON.parse(wire)));
    }
    const result = read();
    pending.set(key,result);
    try {
      const raw = await result;
      const value = JSON.parse(raw);
      if (graph && !watched && pending.get(key) === result && raw.length <= 32768 && complete(value)) {
        if (saved.size >= 32) saved.delete(saved.keys().next().value);
        saved.set(key,{at:value.at,raw});
      }
      return value;
    } finally {
      if (pending.get(key) === result) pending.delete(key);
    }
  }
  return request;
}

function createTaskUsage() {
  let totals = new Map(), events = new Map();
  function add(next,seen,{provider,model,input,output,cached=0,usd,usdPerMillion:rates,eventId}) {
    const count = n=>Number.isSafeInteger(n) && n>=0;
    const cost = n=>Number.isFinite(n) && n>=0;
    const label = s=>typeof s==="string" && s.length<=256 && s.trim();
    if (!label(model) || (provider!==undefined && !label(provider)) ||
        ![input,output,cached].every(count) || cached>input ||
        (usd!==undefined && (!cost(usd) || rates!==undefined)) ||
        (rates!==undefined && (!Array.isArray(rates) || ![2,3].includes(rates.length) ||
          !Array.from(rates).every(cost))))
      throw new Error("Expected model, token counts and optional cost or rates");

    const scope = JSON.stringify([provider,model]);
    if (eventId!==undefined) {
      if (!label(eventId)) throw new Error("Expected event ID");
      const id = JSON.stringify([provider,eventId]);
      const event = JSON.stringify([model,input,output,cached,usd,rates]);
      if (seen.get(id)===event) return;
      if (seen.has(id)) throw new Error("Conflicting usage event");
      seen.set(id,event);
    }
    const row = next.get(scope)??{model,...(provider===undefined?{}:{provider}),input:0,output:0,cached:0,usd:0};
    const amount = usd ?? (!rates || (cached && rates.length<3) ? null :
      ((input-cached)*rates[0]+output*rates[1]+cached*(rates[2]??0))/1e6);
    if (amount!==null && !cost(amount)) throw new Error("Cost overflow");
    const aggregate = {...row,input:row.input+input,output:row.output+output,cached:row.cached+cached,
      usd:amount===null || row.usd===null ? null : row.usd+amount};
    if (![aggregate.input,aggregate.output,aggregate.cached].every(count)) throw new Error("Usage overflow");
    if (aggregate.usd!==null && !cost(aggregate.usd)) throw new Error("Cost overflow");
    next.set(scope,aggregate);
  }
  function recordReceipts(receipts) {
    if (!Array.isArray(receipts) || !receipts.length || receipts.length>128)
      throw new Error("Expected 1–128 usage receipts");
    const next = new Map(totals), seen = new Map(events);
    for (const receipt of receipts) add(next,seen,receipt);
    if (next.size>128 || seen.size>4096) throw new Error("Too many usage receipts");
    if (!Number.isFinite(Array.from(next.values()).reduce((sum,row)=>sum+(row.usd??0),0)))
      throw new Error("Cost overflow");
    totals=next;
    events=seen;
  }
  function summary() {
    const usage = Array.from(totals.values(),row=>({...row}));
    return {usage,totalUsd:usage.length && usage.every(row=>row.usd!==null)
      ? usage.reduce((sum,row)=>sum+row.usd,0):null};
  }
  function importUsage(receipts) {
    if (Array.isArray(receipts) && receipts.some(receipt=>receipt?.eventId===undefined))
      throw new Error("Expected an event ID on each imported receipt");
    recordReceipts(receipts);
  }
  return {record:receipt=>recordReceipts([receipt]),importUsage,summary};
}
