#!/usr/bin/env python3
"""Require exact-SHA CI, PHP and either real GPU or verified CLI-only evidence."""
import argparse, json, re, subprocess, time
from pathlib import Path

def gpu_context(version):
    match = re.fullmatch(r'v\d+\.\d+\.\d+-alpha\.(\d+)', version)
    if not match:
        raise ValueError(f'invalid release version: {version}')
    return f'alpha{match.group(1)}/real-gpu'

def cli_only(sha, binary):
    root = Path(__file__).resolve().parents[1]
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip() != sha:
        raise ValueError('release checkout does not match the candidate')
    paths = subprocess.check_output([
        'git', 'ls-tree', '-r', '--name-only', sha, '--',
        'crates/cgrx-cli/web', 'crates/cgrx-cli/src/visualize.rs',
        'crates/cgrx-cli/src/visualize', 'scripts/bench_graph.tsx',
        'scripts/build_graph_bench.mjs', 'tests/browser/visualizer.spec.ts',
    ], cwd=root, text=True)
    if paths:
        return False
    source = subprocess.run([
        'git', 'grep', '-qiE', 'visualiz|webgl', sha, '--', 'crates/cgrx-cli/src',
    ], cwd=root)
    if source.returncode != 1:
        return False
    probe = subprocess.run([binary, 'visualize', '--help'], capture_output=True,
                           text=True, timeout=15, stdin=subprocess.DEVNULL, env={})
    return (probe.returncode == 2 and not probe.stdout
            and probe.stderr.strip() == 'cgrx: unknown command visualize')


def ready(runs, statuses, sha, version, *, cli_only=False):
    workflows = {name: next((r for r in runs if r.get('head_sha') == sha and r.get('name') == name), {}).get('conclusion') == 'success' for name in ['CI', 'PHP validation']}
    # Statuses are newest first: an older success cannot override a newer failure.
    gpu = next((s for s in statuses if s.get('context') == gpu_context(version)), {})
    return all(workflows.values()) and (cli_only or gpu.get('state') == 'success')

if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--repo', required=True)
    parser.add_argument('--sha', required=True)
    parser.add_argument('--timeout', type=int, default=1800)
    parser.add_argument('--binary', type=Path)
    args = parser.parse_args()
    version = (Path(__file__).resolve().parents[1] / 'RELEASE_VERSION').read_text().strip()
    gpu_context(version)
    verified_cli = args.binary is not None and cli_only(args.sha, args.binary.resolve(strict=True))
    print('Verified CLI-only release' if verified_cli else f'Requiring {gpu_context(version)}', flush=True)
    def api(path):
        # Per-call timeout so a blackholed network cannot outlive the deadline.
        try:
            return json.loads(subprocess.check_output(['gh', 'api', f'repos/{args.repo}/{path}'], text=True, timeout=60))
        except subprocess.TimeoutExpired:
            return {}
    deadline = time.monotonic() + args.timeout
    while True:
        runs = api(f'actions/runs?head_sha={args.sha}&per_page=100').get('workflow_runs', [])
        statuses = api(f'commits/{args.sha}/statuses?per_page=100')
        if not isinstance(statuses, list): statuses = []
        if ready(runs, statuses, args.sha, version, cli_only=verified_cli):
            print(f'all release gates passed for {args.sha}')
            break
        if time.monotonic() >= deadline: raise SystemExit(f'release gates incomplete for {args.sha}; no publication')
        time.sleep(15)
