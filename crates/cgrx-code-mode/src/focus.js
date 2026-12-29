const focusHistory = new Map();

function createFocus(intent, paths) {
  const cleanPath = path => typeof path === "string" ? path.replace(/^(\.\/)+/, "") : "";
  const words = value => new Set(typeof value === "string"
    ? value.replace(/([a-z0-9])([A-Z])/g, "$1 $2")
      .toLowerCase().match(/[\p{L}\p{N}]+/gu)
    : []);
  const terms = words(intent);
  const explicit = new Set((Array.isArray(paths) ? paths : []).map(cleanPath).filter(Boolean));
  const intentKey = typeof intent==="string" ? intent.trim().toLowerCase() : "";
  const judgments = focusHistory.get(intentKey) ?? new Map();
  const judgment = path => (focusHistory.get(intentKey) ?? judgments).get(path) ?? 0;

  function score(path,symbol) {
    const pathWords = words(path);
    const symbolWords = words(symbol);
    let value = (explicit.has(path) ? 100 : 0) + judgment(path);
    for (const term of terms) {
      if (symbolWords.has(term)) value += 4;
      if (pathWords.has(term)) value += 2;
    }
    return value;
  }

  function rank(rows, budget) {
    if (!Array.isArray(rows) || !Number.isFinite(budget) || budget <= 0) return [];
    const candidates = [];
    rows.forEach((row, index) => {
      if (typeof row?.source !== "string" || !row.source) return;
      const cost = tokens(row.source);
      if (!Number.isFinite(cost) || cost < 0 || cost > budget) return;

      const path = cleanPath(row.path);
      candidates.push({index,cost,path,score:score(path,row.symbol??row.name)});
    });

    candidates.sort((a, b) => b.score - a.score || a.index - b.index);
    const selected = [];
    const deferred = [];
    let nextDeferred = 0;
    const seen = new Set();
    function include(candidate) {
      selected.push(candidate.index);
      budget -= candidate.cost;
    }
    for (const candidate of candidates) {
      if (candidate.cost > budget) continue;
      // Merge repeated files back into the ranking with a diversity penalty.
      while (nextDeferred < deferred.length) {
        const repeat = deferred[nextDeferred];
        if (repeat.cost <= budget) {
          const difference = repeat.score - 3 - candidate.score;
          if (difference < 0 || (difference === 0 && repeat.index > candidate.index)) break;
          include(repeat);
        }
        nextDeferred++;
      }
      if (candidate.cost > budget) continue;
      if (candidate.path && seen.has(candidate.path)) {
        deferred.push(candidate);
      } else {
        include(candidate);
        if (candidate.path) seen.add(candidate.path);
      }
    }
    for (; nextDeferred < deferred.length; nextDeferred++) {
      const candidate = deferred[nextDeferred];
      if (candidate.cost <= budget) include(candidate);
    }
    return selected;
  }

  async function prefetch(context,budget,sourceAllowance) {
    const snapshot = context?.snapshot;
    const compact = !snapshot && typeof context?.at === "string" && /^.+@\d+$/.test(context.at)
      && !!context.working_tree_digest;
    if (!repoOverride || context?.repo !== repoOverride ||
        (!compact && (!snapshot?.working_tree_digest ||
        !snapshot.repo_revision || !Number.isFinite(snapshot.graph_generation))) ||
        !Number.isFinite(budget) || budget < 512 ||
        !Number.isFinite(sourceAllowance) || sourceAllowance < 1) return context;

    const definitions = Array.isArray(context.definitions) ? context.definitions : [];
    const known = new Set(definitions.map(row => JSON.stringify([cleanPath(row?.path), row?.symbol])));
    const verifying = ["test", "tests", "verify", "coverage", "regression"].some(term => terms.has(term));
    const changing = ["change", "edit", "fix", "refactor", "rename"].some(term => terms.has(term));
    let best, highest = -Infinity;
    for (const [basis, action, weight] of [
      ["dependencies", "inspect_dependency", 0],
      ["callers", "inspect_caller", changing ? 4 : 0],
      ["tests", "inspect_test", verifying ? 6 : 0],
    ]) {
      const rows = context[basis];
      if (!Array.isArray(rows)) continue;
      for (const row of rows.slice(0, 32)) {
        const path = cleanPath(row?.path), symbol = row?.symbol;
        if (!path || path.startsWith("/") || /^[a-z]:/i.test(path) || path.includes("\\") ||
            path.length > 1024 || path.split("/").some(part => ["", ".", "..", ".git"].includes(part)) ||
            typeof symbol !== "string" || !symbol.trim() || symbol.length > 1024 ||
            (explicit.size && !explicit.has(path)) || judgment(path) < 0 ||
            known.has(JSON.stringify([path, symbol]))) continue;
        const priority = score(path, symbol) + weight;
        if (priority > highest) {
          highest = priority;
          best = { action, path, symbol, basis };
        }
      }
    }
    if (!best) return context;
    const cost = tokens(best);
    if (!Number.isFinite(cost) || cost > budget) return context;
    const analysis = { ...context, predictedNext: best };

    const result = await obj.context({ task: best.symbol, paths: [best.path], budget: 512, include_memory: false })
      .catch(() => null);
    if (result?.repo !== context.repo || (compact
        ? result.at !== context.at || result.working_tree_digest !== context.working_tree_digest
        : result?.snapshot?.repo_revision !== snapshot.repo_revision ||
        result?.snapshot?.graph_generation !== snapshot.graph_generation ||
        result?.snapshot?.working_tree_digest !== snapshot.working_tree_digest)) return analysis;
    if (!Array.isArray(result.definitions)) return analysis;
    const row = result.definitions.find(item => item?.path === best.path && item.symbol === best.symbol &&
      !item.partial && typeof item.symbol_ref === "string" && item.symbol_ref.startsWith("cgrxs2.") &&
      typeof item.source === "string" && item.source);
    const excerptCost = row && tokens([row]);
    return Number.isFinite(excerptCost) && excerptCost <= sourceAllowance && cost + excerptCost <= budget
      ? { ...analysis, prefetched: [row] } : analysis;
  }

  function feedback(path, helpful) {
    const key = cleanPath(path);
    if (!key || key.length>1024 || typeof helpful!=="boolean") return;
    const history = focusHistory.get(intentKey) ?? judgments;
    if (history.size>=64 && !history.has(key)) history.delete(history.keys().next().value);
    history.set(key,helpful?12:-12);
    if (intentKey && intentKey.length<=1024) {
      if (focusHistory.size>=64 && !focusHistory.has(intentKey))
        focusHistory.delete(focusHistory.keys().next().value);
      focusHistory.set(intentKey,history);
    }
  }

  return {rank,feedback,prefetch};
}
