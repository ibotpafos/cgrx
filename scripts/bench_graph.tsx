import { gpuResources } from "./webgl-meter";
// Local real-GPU harness. Build with esbuild; see docs/alpha15-performance.md.
import React, { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ProjectCanvas } from '../crates/cgrx-cli/web/components/ProjectCanvas';
import type { ProjectCanvasHandle } from '../crates/cgrx-cli/web/components/ProjectCanvas';
import { graphFixture } from '../crates/cgrx-cli/web/graph-fixtures.js';
import { decodeTopology } from '../crates/cgrx-cli/web/topology.js';
import { projectCodeMap } from '../crates/cgrx-cli/web/repository-map.js';
import { layoutMetrics } from '../crates/cgrx-cli/web/layout-client.js';
import type { ProjectMap } from '../crates/cgrx-cli/web/types';
const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
const p95 = (a: number[]) => [...a].sort((a,b) => a-b)[Math.ceil(a.length * .95) - 1];
function Bench() {
  const [graph, setGraph] = useState<ProjectMap | null>(null), [report, setReport] = useState<any>({ status: 'idle' });
  const ref = useRef<ProjectCanvasHandle>(null);
  const picked = useRef(0), running = useRef(false), clickStarted = useRef(0);
  const [pickReport, setPickReport] = useState<any>(null);
  useEffect(() => {
    const start = () => { clickStarted.current = performance.now(); };
    document.addEventListener('click', start, true);
    return () => document.removeEventListener('click', start, true);
  }, []);
  function pick(kind: string) {
    picked.current = performance.now();
    requestAnimationFrame(() => {
      const result = { type: 'selection', kind, reactionMs: performance.now() - clickStarted.current };
      setPickReport(result); void fetch('/report', { method: 'POST', body: JSON.stringify(result) });
    });
  }
  async function run(count: number) {
    if (running.current) return; running.current = true;
    setGraph(null); setReport({ status: 'running', count }); await wait(200);
    const glCanvas = document.createElement('canvas'), gl = glCanvas.getContext('webgl2')!;
    const info = gl.getExtension('WEBGL_debug_renderer_info'); const gpu = info ? gl.getParameter(info.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER); gl.getExtension('WEBGL_lose_context')?.loseContext();
    const wire = graphFixture(count), received = performance.now(), started = received, value = decodeTopology(wire).graph;
    const next = projectCodeMap(value) as ProjectMap;
    setGraph(next);
    const deadline = performance.now() + 20000;
    while (Number(document.querySelector<HTMLElement>('.project-sigma')?.dataset.renderedEdges) !== count * 6) {
      if (performance.now() > deadline) throw Error('interactive deadline'); await wait(10);
    }
    const interactiveMs = performance.now() - received;
    while (layoutMetrics.activeWorkers) { if (performance.now() > deadline) throw Error('layout deadline'); await wait(50); }
    await wait(500);
    const frameMs: number[] = []; let last = performance.now();
    for (let i = 0; i < 180; i++) {
      await new Promise<void>(resolve => requestAnimationFrame(() => { const now = performance.now(); frameMs.push(now - last); last = now; ref.current?.zoom(i % 60 < 30 ? 1.005 : 1 / 1.005); resolve(); }));
    }
    const build = await (await fetch('/build.json', { cache: 'no-store' })).json();
    const output = { build, status: 'complete', count, edges: count * 6, gpu, browser: navigator.userAgent, devicePixelRatio,
      interactiveMs, layoutMs: layoutMetrics.lastDurationMs, frameP95Ms: p95(frameMs), activeWorkers: layoutMetrics.activeWorkers, gpuResources: { ...gpuResources }, totalMs: performance.now() - started };
    setReport(output); running.current = false; await fetch('/report', { method: 'POST', body: JSON.stringify(output) });
  }
  async function switches() {
    if (running.current) return; running.current = true;
    const samples = [];
    for (let i = 0; i < 20; i++) {
      setGraph(null); await wait(60);
      setGraph(projectCodeMap(decodeTopology(graphFixture(1000)).graph) as ProjectMap);
      await wait(300);
      while (layoutMetrics.activeWorkers) await wait(30);
      samples.push({ workers: layoutMetrics.activeWorkers, resources: { ...gpuResources }, canvases: document.querySelectorAll('canvas').length });
    }
    setGraph(null); await wait(100);
    const build = await (await fetch('/build.json', { cache: 'no-store' })).json();
    const result = { build, type: 'switches', samples, after: { workers: layoutMetrics.activeWorkers, resources: { ...gpuResources }, canvases: document.querySelectorAll('canvas').length } };
    setReport(result); running.current = false; await fetch('/report', { method: 'POST', body: JSON.stringify(result) });
  }
  return <><header style={{ height: 70 }}>{[1000,5000,20000].map(n => <button key={n} onClick={() => void run(n).catch(error => { running.current = false; setReport({ error: error.message }); })}>{n}</button>)}<button onClick={() => ref.current?.focusNode(graph!.nodes[0].node_id)}>Focus node</button><button onClick={() => void switches()}>20 switches</button><button onClick={() => { for (const c of document.querySelectorAll<HTMLCanvasElement>('.project-sigma canvas')) { const gl = c.getContext('webgl2') || c.getContext('webgl'); if (gl) { gl.getExtension('WEBGL_lose_context')?.loseContext(); break; } } }}>Lose context</button></header>
    <div style={{ position: 'absolute', top: 80, bottom: 150, left: 0, right: 0 }}>
      {graph && <ProjectCanvas graph={graph} selectedId={null} ref={ref} onNodeSelect={() => pick("node")} onNodeOpen={() => {}} onEdgeSelect={() => pick("edge")}/>}</div>
    <pre id="report" style={{ position: 'absolute', bottom: 0, height: 140, overflow: 'auto', color: 'white' }}>{JSON.stringify({ ...report, pick: pickReport }, null, 2)}</pre></>;
}
createRoot(document.getElementById('root')!).render(<Bench/>);
