if (obj.trace_path && obj.get_code_snippet && obj.find_usages) {
  obj.dataFlow = async ({symbol, path, symbol_ref, depth = 2} = {}) => {
    if ((typeof symbol !== "string" || !symbol.trim()) || !Number.isInteger(depth) || depth < 1 || depth > 3) {
      throw new CgrxError("invalid_arguments", "dataFlow requires a symbol and depth 1–3");
    }

    const scope = {relation_kinds: ["CALLS"]};
    const trace = await obj.trace_path({
      symbol, path, symbol_ref, depth, scope,
      direction: "callees", limit: 6, evidence: "static"
    });
    const {at, root} = trace;
    const snapshot = trace.snapshot ?? at;
    const unpack = response => response.rows.map(row => Object.fromEntries(
      response.cols.map((column, i) => [column, row[i]])
    ));
    const proven = [];
    const unknown = [];
    let truncated = Boolean(trace.truncated || trace.more);
    const gaps = (reason, at) => {
      if (unknown.length < 24) unknown.push({reason, ...at});
      else truncated = true;
    };
    const emit = edge => {
      if (proven.length < 48) proven.push(edge);
      else truncated = true;
    };
    const result = () => ({
      snapshot, root, proven, unknown, truncated,
      partial: truncated || unknown.length > 0
    });
    const sameSnapshot = response => snapshot != null &&
      JSON.stringify(response?.snapshot ?? response?.at) === JSON.stringify(snapshot);
    if (!root?.symbol_ref || !snapshot) {
      gaps("trace_evidence_unavailable");
      return result();
    }
    if (trace.coverage_gap_count || trace.gaps || trace.partial) gaps("incomplete_trace");

    const inspect = async endpoint => {
      if (!endpoint.path?.endsWith(".ts") || endpoint.path.endsWith(".d.ts")) {
        return {reason: "unsupported_language"};
      }
      const {symbol, path, symbol_ref} = endpoint;
      const snippet = await obj.get_code_snippet({symbol, path, symbol_ref}).catch(() => null);
      const offset = snippet?.body_span?.start;
      if (!sameSnapshot(snippet) || snippet.symbol_ref !== symbol_ref || snippet.path !== path ||
          (snippet.provenance !== "SYNTAX" && !snippet.at) || !Number.isSafeInteger(offset) || offset < 0 ||
          typeof snippet.source !== "string") {
        return {reason: "snippet_evidence_unavailable"};
      }
      const body = JSON.parse(__cgrx_parse_flow(snippet.source));
      return body ? {body, offset} : {reason: "unsupported_function"};
    };

    const entry = await inspect(root);
    if (!entry.body) {
      gaps(entry.reason, {function: root});
      return result();
    }
    const sites = new Map();
    const siteKey = (caller, site) =>
      JSON.stringify([caller, site.path, site.span.start, site.span.end]);
    const nodes = trace.nodes ?? unpack(trace).map(row => ({
      symbol: row.symbol, path: trace.paths[row.path_id], symbol_ref: row.symbol_ref
    }));
    const candidates = await Promise.all(nodes.slice(0, 6).map(async target => {
      const flow = await inspect(target);
      const usages = await obj.find_usages({
        symbol: target.symbol, path: target.path, symbol_ref: target.symbol_ref,
        scope, depth: 1, limit: 24, evidence: "static"
      }).catch(() => null);
      return {target, flow, usages};
    }));
    for (const {target, flow, usages} of candidates) {
      if (!sameSnapshot(usages) || usages.target?.symbol_ref !== target.symbol_ref) {
        gaps("call_site_evidence_unavailable", {function: target});
        continue;
      }
      if (usages.truncated || usages.more || usages.partial || usages.coverage_gap_count || usages.gaps) {
        gaps("incomplete_call_sites", {function: target});
      }
      const rows = usages.usages ?? unpack(usages).map(row => ({
        source: {symbol_ref: row.source_ref, path: usages.paths[row.path_id]},
        via: {symbol_ref: row.via_ref},
        relation: row.relation,
        site: {path: usages.paths[row.path_id], span: {start: row.site_start, end: row.site_end}}
      }));
      for (const row of rows.slice(0, 24)) {
        const site = row.site;
        if (row.relation !== "CALLS" || row.via?.symbol_ref !== target.symbol_ref ||
            !row.source?.symbol_ref || site?.path !== row.source.path || !site?.span) continue;
        const key = siteKey(row.source.symbol_ref, site);
        const previous = sites.get(key);
        if (!previous) sites.set(key, {target, flow});
        else if (previous.target.symbol_ref !== target.symbol_ref) previous.ambiguous = true;
      }
    }

    let fuel = 192;
    const spend = () => {
      if (fuel-- > 0) return true;
      truncated = true;
      return false;
    };
    const truth = expression => {
      if (!expression.test) return expression.truth;
      const operand = truth(expression.test);
      return operand === undefined ? operand : !operand;
    };
    const visit = (fn, flow, inputs, remaining, invocation) => {
      const {body, offset} = flow;
      const returns = [];
      const siteFor = ({span}) => ({
        path: fn.path, span: {start: offset + span.start, end: offset + span.end}
      });
      const evaluate = (expression, values, promiseMode) => {
        if (!spend()) return;
        const site = siteFor(expression);
        if (expression.read) {
          const value = values.get(expression.read);
          if (!values.has(expression.read)) gaps("untracked_binding", {function: fn, site});
          if (value === null) gaps("uninitialized_binding", {function: fn, site});
          return value ?? undefined;
        }
        if (expression.literal) return;
        if (expression.test) {
          evaluate(expression.test, values);
          return;
        }
        if (expression.awaited) return evaluate(expression.awaited, values, true);

        const args = expression.args.map(arg => evaluate(arg, values));
        const resolved = sites.get(siteKey(fn.symbol_ref, site));
        let reason;
        if (!remaining) reason = "depth_limit";
        else if (values.has(expression.call) || !resolved || resolved.ambiguous) {
          reason = "unresolved_call";
        } else if (!resolved.flow.body) reason = resolved.flow.reason;
        else if (args.length !== resolved.flow.body.params.length) reason = "unsupported_arity";
        if (reason) {
          gaps(reason, {function: fn, callee: expression.call, site});
          return;
        }

        const {target, flow: callee} = resolved;
        args.forEach((origin, index) => {
          if (origin) emit({
            kind: "argument", origin, caller: fn, function: target,
            parameter: callee.body.params[index], index, site
          });
        });
        const origin = visit(target, callee, args, remaining - 1, site);
        if (callee.body.async && !promiseMode && origin) {
          gaps("unawaited_async_result", {function: fn, callee: expression.call, site});
          return;
        }
        return origin;
      };

      // shortcut: only immutable loop bodies are followed, upgrade with a fixed-point analysis for writes.
      const execute = (statements, outer) => {
        const values = new Map(outer);
        for (const statement of statements) {
          for (const local of statement.locals ?? []) values.set(local.name, null);
        }
        for (const statement of statements) {
          if (!spend()) return "unknown";
          const {kind, value} = statement;
          const unsupported = () => {
            gaps("unsupported_statement", {function: fn, site: siteFor(statement)});
            return "unknown";
          };
          if (kind === "locals") {
            for (const local of statement.locals) {
              if (!local.value) return unsupported();
              values.set(local.name, evaluate(local.value, values));
            }
          } else if (kind === "return") {
            const origin = value && evaluate(value, values, body.async);
            returns.push(origin);
            if (origin) emit({kind: "return", origin, function: fn, invocation, site: siteFor(value)});
            return "return";
          } else if (kind === "expression") {
            evaluate(value, values);
          } else if (kind === "block") {
            const outcome = execute(statement.body, values);
            if (outcome !== "continue") return outcome;
          } else if (kind === "if" || kind === "while") {
            const edgeCount = proven.length;
            const canTake = truth(value) !== false;
            const canSkip = truth(value) !== true;
            evaluate(value, values);
            const taken = canTake ? execute(statement.body, values) : "return";
            const skipped = !canSkip ? "return" :
              kind === "if" ? execute(statement.otherwise, values) : "continue";
            if (taken === "unknown" || skipped === "unknown") {
              if (kind === "while") proven.length = edgeCount;
              return "unknown";
            }
            if (taken === "return" && skipped === "return") return "return";
            if (kind === "while" && !canSkip) {
              gaps("non_fallthrough_loop", {function: fn, site: siteFor(statement)});
              return "unknown";
            }
          } else {
            return unsupported();
          }
        }
        return "continue";
      };
      const bindings = new Map(body.params.map((name, i) => [name, inputs[i]]));
      const outcome = execute(body.statements, bindings);
      if (outcome === "return" && returns[0] && returns.every(origin => origin === returns[0])) {
        return returns[0];
      }
      if (outcome === "continue") gaps("implicit_return", {function: fn});
      else if (outcome === "return" && new Set(returns).size > 1) gaps("divergent_returns", {function: fn});
    };
    visit(root, entry, entry.body.params.map((parameter, index) => ({
      function: root, parameter, index
    })), depth);
    return result();
  };
}
