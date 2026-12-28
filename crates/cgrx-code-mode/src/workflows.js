// The existing Code Mode store handles persistent, user-defined scripts.
const countTokens = globalThis.__cgrx_count;
const tokens = value => {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return typeof text === "string" && text.length <= 262144 ? countTokens(text) ?? null : null;
};
let previousReview;
const runWorkflow = async (name, args = {}) => {
  switch (name) {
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
        for (const field of ["changes","consumers","file_changes","findings","tests","cases","checks"]) {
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
  async measure(method, args = {}) {
    if (!METHODS.includes(method) || DESCRIBE_MAP[method]?.effect !== false)
      throw new Error("Expected read-only method");
    const result = await obj[method](args);
    return {method, requestTokens:tokens(args), resultTokens:tokens(result), result};
  }
});
