// An import establishes a dependency, not a call.
if (obj.get_architecture) obj.crossRepoGraph = async ({repos, modules, limit = 20} = {}) => {
  const isRoot = path => typeof path === "string" && path.startsWith("/") &&
    path.length <= 4096 && path.slice(1).split("/").every(part => part && part !== "." && part !== "..");
  const discover = modules === undefined;
  if (!Array.isArray(repos) || repos.length < 2 || repos.length > 8 ||
      !repos.every(isRoot) || new Set(repos).size !== repos.length ||
      !Number.isInteger(limit) || limit < 1 || limit > 50 ||
      (!discover && (!Array.isArray(modules) || !modules.length || modules.length > 32))) {
    throw new CgrxError("invalid_arguments", "Expected 2–8 distinct absolute repo roots, optional 1–32 modules and limit 1–50");
  }
  const key = ({language, specifier}) => JSON.stringify([language, specifier]);
  const providers = new Map();
  for (const module of modules ?? []) {
    if (!module || !repos.includes(module.repo) ||
        !["typescript", "python"].includes(module.language) ||
        typeof module.specifier !== "string" || !module.specifier.length ||
        module.specifier.length > 256 || providers.has(key(module))) {
      throw new CgrxError("invalid_arguments", "Each module needs a unique language and exact specifier with a selected provider repo");
    }
    providers.set(key(module), [module.repo]);
  }
  const packets = await Promise.all(repos.map(repo =>
    obj.at(repo).get_architecture({limit}).nothrow()));
  const edges = [], gaps = [], selected = new Map();
  let truncated = false;
  for (const [index, repo] of repos.entries()) {
    const {ok, value: packet, error} = packets[index];
    if (!ok || !Array.isArray(packet?.external_imports)) {
      gaps.push({repo, reason: ok ? "import_evidence_unavailable" : "read_failed", code:error?.code});
      continue;
    }
    if (packet.repo !== repo) {
      gaps.push({repo, reason:"repository_identity_mismatch"});
      continue;
    }
    if (packet.external_imports_more || packet.coverage_gap_count || packet.gaps || packet.partial) {
      gaps.push({repo, reason: packet.external_imports_more ? "import_limit" : "index_coverage"});
    }
    selected.set(repo, packet);
    if (!discover) continue;
    const metadata = packet.module_provider;
    if (metadata?.status === "found" && metadata.language === "typescript" &&
        typeof metadata.specifier === "string" && metadata.specifier.length <= 214) {
      const identity = key(metadata);
      if (!providers.has(identity)) providers.set(identity, []);
      providers.get(identity).push(repo);
    } else if (metadata?.status !== "absent") {
      gaps.push({repo, reason:"provider_metadata_unavailable"});
    }
  }
  const ambiguous = new Set();
  for (const [repo, packet] of selected) {
    for (const evidence of packet.external_imports) {
      const identity = key(evidence);
      const candidates = providers.get(identity);
      if (candidates?.length > 1) {
        if (!ambiguous.has(identity)) {
          ambiguous.add(identity);
          gaps.push({reason:"ambiguous_provider", language:evidence.language,
            specifier:evidence.specifier, provider_repos:candidates});
        }
        continue;
      }
      const provider = candidates?.[0];
      if (provider === repo || !selected.has(provider)) continue;
      if (edges.length === limit) {
        truncated = true;
        break;
      }
      edges.push({kind:"IMPORTS", consumer_repo:repo, provider_repo:provider,
        provider_binding:discover ? "package_json" : "caller_declared", snapshot:packet.snapshot, at:packet.at, evidence});
    }
  }
  return {edges, gaps, truncated, partial: truncated || gaps.length > 0};
};
