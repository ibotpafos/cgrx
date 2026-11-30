import test from "node:test";
import assert from "node:assert/strict";

import { createState, projectArchitecture, projectChangeMissions, projectRepositoryMap, reduce, serializeChangeMissionHandoff, summarizeBoundedResult } from "../state.js";

const snapshot = {
  repo_revision: "a".repeat(40),
  working_tree_digest: "b".repeat(64),
  graph_generation: 7
};

test("state keeps selection and camera for the same graph identity", () => {
  let state = createState(snapshot);
  state = reduce(state, { type: "select", nodeId: 42 });
  state = reduce(state, { type: "camera", camera: { x: 10, y: 20, scale: 1.4 } });
  state = reduce(state, { type: "graph", snapshot, nodeIds: [42, 51], generation: 2 });
  assert.equal(state.selectedNodeId, 42);
  assert.deepEqual(state.camera, { x: 10, y: 20, scale: 1.4 });
  assert.equal(state.requestGeneration, 2);
});

test("state exposes current graph modes", () => {
  assert.equal(createState(snapshot).mode, "project");
  for (const mode of ["project", "current", "architecture", "changes"]) {
    assert.equal(reduce(createState(snapshot), { type: "mode", mode }).mode, mode);
  }
  for (const mode of ["preview", "compare", "history", "unknown"]) {
    assert.throws(() => reduce(createState(snapshot), { type: "mode", mode }));
  }
});

test("project repository map groups packages and exposes symbol representatives", () => {
  const graph = projectRepositoryMap({
    snapshot,
    package_depth: 2,
    packages: [
      { name: "clients/web", files: 20, symbols: 40, fan_in: 4, fan_out: 9 },
      { name: "services/api", files: 12, symbols: 31, fan_in: 8, fan_out: 3 }
    ],
    boundaries: [{ source: "clients/web", target: "services/api", edges: 7, relations: ["CALLS", "IMPORTS"], confidence: "PROVEN" }],
    communities: [{ packages: ["clients/web", "services/api"], cohesion: .8, internal_weight: 14, cut_weight: 2 }],
    symbol_communities: [{ top_nodes: [{ node_id: 9, symbol: "connect", path: "clients/web/connect.ts", weighted_degree: 12 }] }],
    cycles: [{ packages: ["clients/web", "services/api"] }],
    totals: { packages: 2, boundaries: 1 },
    partial: false
  });
  assert.equal(graph.nodes.length, 2);
  assert.equal(graph.nodes[0].community, "community:0");
  assert.equal(graph.nodes[0].representatives[0].symbol, "connect");
  assert.equal(graph.nodes[0].cycle, true);
  assert.equal(graph.edges[0].weight, 7);
  assert.equal(graph.communities[0].packages.length, 2);
});

test("new snapshot invalidates older graph responses", () => {
  let state = reduce(createState(snapshot), { type: "request", generation: 4 });
  const nextSnapshot = { ...snapshot, graph_generation: 8 };
  state = reduce(state, { type: "status", snapshot: nextSnapshot });
  assert.equal(state.freshness, "stale");

  const ignored = reduce(state, {
    type: "graph",
    snapshot,
    nodeIds: [42],
    generation: 3
  });
  assert.deepEqual(ignored, state);
});

test("architecture projection turns proven package boundaries into graph evidence", () => {
  const graph = projectArchitecture({
    snapshot,
    packages: [
      { name: "api", files: 2, symbols: 4, fan_in: 1, fan_out: 2 },
      { name: "core", files: 1, symbols: 3, fan_in: 2, fan_out: 1 }
    ],
    boundaries: [{
      source: "api", target: "core", edges: 2, relations: ["CALLS"],
      confidence: "PROVEN", evidence: [{ path: "api/handler.ts", span: { start: 10, end: 20 } }]
    }],
    cycles: [{ packages: ["api", "core"], kind: "PACKAGE_CALL_CYCLE" }],
    partial: false
  });
  assert.deepEqual(graph.nodes.map((node) => node.node_id), ["package:api", "package:core"]);
  assert.equal(graph.edges[0].source, "package:api");
  assert.equal(graph.edges[0].target, "package:core");
  assert.equal(graph.edges[0].confidence, "PROVEN");
  assert.equal(graph.nodes[0].cycle, true);
  assert.equal(graph.root.symbol, "Architecture");
});

test("bounded refactor results expose shown count and coverage limits", () => {
  assert.deepEqual(summarizeBoundedResult({
    total: 680,
    candidates: Array(8).fill({}),
    partial: true,
    coverage_gap_count: 2351
  }), {
    count: "8/680 · partial",
    note: "Bounded result · 2351 coverage gaps."
  });
  assert.deepEqual(summarizeBoundedResult({ total: 1, candidates: [{}], partial: false }), {
    count: "1",
    note: ""
  });
});

test("change missions preserve execution groups, dependencies, blockers and exact handoff", () => {
  const handoff = { schema_version: "cgrx.agent.change-missions.v1", llm_used: false, missions: [{ mission_id: "m1" }] };
  const projection = projectChangeMissions({ change_plan: {
    snapshot,
    missions: [
      { mission_id: "m1", kind: "review_changed_path", parallel_group: 0, change_paths: ["a.ts"], review_paths: ["a.ts"], finding_indexes: [], impact_indexes: [], related_test_indexes: [0], depends_on: [], blocked_by_gaps: false },
      { mission_id: "m2", kind: "changed_dependency", parallel_group: 1, change_paths: ["b.ts"], review_paths: ["a.ts"], finding_indexes: [], impact_indexes: [0], related_test_indexes: [], depends_on: ["m1"], blocked_by_gaps: true }
    ],
    execution_order: [["m1"], ["m2"]],
    totals: { missions: 2, parallel_groups: 2, blocked: 1 },
    partial: true,
    agent_handoff: handoff
  }});
  assert.deepEqual(projection.groups.map((group) => group.missions.map((mission) => mission.mission_id)), [["m1"], ["m2"]]);
  assert.deepEqual(projection.dependencies, [{ source: "m1", target: "m2" }]);
  assert.equal(projection.missions[0].testCount, 1);
  assert.equal(projection.missions[1].evidenceCount, 1);
  assert.equal(projection.missions[1].blocked_by_gaps, true);
  assert.deepEqual(JSON.parse(serializeChangeMissionHandoff(projection)), handoff);
});
