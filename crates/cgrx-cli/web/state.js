const MODES = new Set(["project", "current", "architecture", "changes"]);

export function createState(snapshot = null) {
  return {
    snapshot,
    mode: "project",
    selectedNodeId: null,
    camera: { x: 0, y: 0, scale: 1 },
    requestGeneration: 0,
    freshness: "live"
  };
}

export function reduce(state, action) {
  switch (action.type) {
    case "mode": {
      if (!MODES.has(action.mode)) throw new Error(`unknown graph mode: ${action.mode}`);
      return { ...state, mode: action.mode };
    }
    case "select":
      return { ...state, selectedNodeId: action.nodeId };
    case "camera":
      return { ...state, camera: { ...action.camera } };
    case "request":
      return { ...state, requestGeneration: action.generation };
    case "status": {
      const changed = snapshotKey(state.snapshot)
        && snapshotKey(state.snapshot) !== snapshotKey(action.snapshot);
      return {
        ...state,
        snapshot: action.snapshot,
        freshness: changed ? "stale" : "live"
      };
    }
    case "graph": {
      if (action.generation < state.requestGeneration) return state;
      const selectedNodeId = action.nodeIds.includes(state.selectedNodeId)
        ? state.selectedNodeId
        : null;
      return {
        ...state,
        snapshot: action.snapshot,
        selectedNodeId,
        requestGeneration: action.generation,
        freshness: "live"
      };
    }
    default:
      throw new Error(`unknown state action: ${action.type}`);
  }
}

export function projectChangeMissions(value) {
  const plan = value?.change_plan || value || {};
  const missions = (plan.missions || []).map((mission) => ({
    ...mission,
    title: mission.change_paths?.[0] || mission.review_paths?.[0] || mission.mission_id,
    evidenceCount: (mission.finding_indexes?.length || 0) + (mission.impact_indexes?.length || 0),
    testCount: mission.related_test_indexes?.length || 0
  }));
  const byId = new Map(missions.map((mission) => [mission.mission_id, mission]));
  const groups = (plan.execution_order || []).map((ids, index) => ({
    index,
    missions: ids.map((id) => byId.get(id)).filter(Boolean)
  }));
  return {
    snapshot: plan.snapshot,
    groups,
    missions,
    dependencies: missions.flatMap((mission) =>
      (mission.depends_on || []).map((source) => ({ source, target: mission.mission_id }))
    ),
    totals: plan.totals || { missions: missions.length, parallel_groups: groups.length, blocked: 0 },
    partial: Boolean(plan.partial),
    agent_handoff: plan.agent_handoff
  };
}

export function serializeChangeMissionHandoff(projection) {
  return JSON.stringify(projection.agent_handoff, null, 2);
}

export function summarizeBoundedResult(value) {
  const shown = value.candidates?.length || 0;
  const partial = Boolean(value.partial);
  const count = `${value.total > shown ? `${shown}/${value.total}` : value.total}${partial ? " · partial" : ""}`;
  const gaps = value.coverage_gap_count || 0;
  return {
    count,
    note: partial
      ? `Bounded result · ${gaps} coverage gaps.`
      : ""
  };
}

export function projectArchitecture(value) {
  const cyclic = new Set((value.cycles || []).flatMap((cycle) => cycle.packages || []));
  const nodes = (value.packages || []).map((item) => ({
    node_id: `package:${item.name}`,
    symbol: item.name,
    path: item.name,
    span: { start: 0, end: 0 },
    source_hash: "package-projection",
    lane: "entrypoints",
    kind: "package",
    files: item.files,
    symbols: item.symbols,
    fan_in: item.fan_in,
    fan_out: item.fan_out,
    cycle: cyclic.has(item.name),
    status: "current"
  }));
  const edges = (value.boundaries || []).map((item) => ({
    source: `package:${item.source}`,
    target: `package:${item.target}`,
    relation: (item.relations || []).join("+") || "CALLS",
    confidence: item.confidence,
    status: "current",
    evidence: item.evidence?.[0],
    evidence_count: item.edges
  }));
  return {
    snapshot: value.snapshot,
    root: { symbol: "Architecture", path: "." },
    nodes,
    edges,
    containers: [],
    partial: value.partial,
    coverage_gap_count: value.coverage_gap_count
  };
}

export function projectRepositoryMap(value) {
  const packages = value.packages || [];
  const packageNames = packages.map((item) => item.name).sort((left, right) => right.length - left.length);
  const packageToCommunity = new Map();
  const communities = (value.communities || []).map((community, index) => {
    const id = `community:${index}`;
    for (const packageName of community.packages || []) packageToCommunity.set(packageName, id);
    return {
      id,
      label: (community.packages || [])[0] || `cluster ${index + 1}`,
      packages: community.packages || [],
      cohesion: Number(community.cohesion || 0),
      internal_weight: Number(community.internal_weight || 0),
      cut_weight: Number(community.cut_weight || 0)
    };
  });
  const unclustered = packages.filter((item) => !packageToCommunity.has(item.name)).map((item) => item.name);
  if (unclustered.length) {
    communities.push({
      id: "community:unclustered",
      label: "unclustered",
      packages: unclustered,
      cohesion: 0,
      internal_weight: 0,
      cut_weight: 0
    });
  }

  const representatives = new Map(packages.map((item) => [item.name, []]));
  const packageForPath = (path) => packageNames.find((name) => path === name || path.startsWith(`${name}/`));
  for (const community of value.symbol_communities || []) {
    for (const node of community.top_nodes || []) {
      const packageName = packageForPath(node.path || "");
      if (!packageName) continue;
      const rows = representatives.get(packageName);
      if (!rows.some((candidate) => candidate.node_id === node.node_id) && rows.length < 6) rows.push(node);
    }
  }

  const cyclic = new Set((value.cycles || []).flatMap((cycle) => cycle.packages || []));
  const nodes = packages.map((item) => ({
    node_id: `package:${item.name}`,
    symbol: item.name,
    path: item.name,
    kind: "project-package",
    community: packageToCommunity.get(item.name) || "community:unclustered",
    files: Number(item.files || 0),
    symbols: Number(item.symbols || 0),
    fan_in: Number(item.fan_in || 0),
    fan_out: Number(item.fan_out || 0),
    degree: Number(item.fan_in || 0) + Number(item.fan_out || 0),
    cycle: cyclic.has(item.name),
    representatives: representatives.get(item.name) || [],
    status: "current"
  }));
  const edges = (value.boundaries || []).map((item) => ({
    source: `package:${item.source}`,
    target: `package:${item.target}`,
    relation: (item.relations || []).join("+") || "DEPENDENCY",
    confidence: item.confidence || "PROVEN",
    weight: Number(item.edges || 1),
    status: "current",
    evidence: item.evidence?.[0]
  }));
  return {
    snapshot: value.snapshot,
    root: { symbol: "Project map", path: "." },
    nodes,
    edges,
    communities,
    totals: value.totals || {},
    partial: Boolean(value.partial),
    coverage_gap_count: Number(value.coverage_gap_count || 0),
    package_depth: value.package_depth
  };
}

export function snapshotKey(snapshot) {
  if (!snapshot) return "";
  return `${snapshot.repo_revision}:${snapshot.working_tree_digest}:${snapshot.graph_generation}`;
}
