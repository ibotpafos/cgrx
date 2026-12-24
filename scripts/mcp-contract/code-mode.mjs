// Real MCP client contract test for Native Rust Code Mode (default mode).
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const binary = path.resolve(process.argv[2] ?? 'target/release/cgrx');
const fixture = fs.mkdtempSync(path.join(os.tmpdir(), 'cgrx-code-mode-contract-'));
try {
  const repo = path.join(fixture, 'app');
  fs.mkdirSync(repo);
  fs.writeFileSync(
    path.join(repo, 'service.ts'),
    'export function alpha(x: number) { return x + 1; }\n' +
      'export function caller() { return alpha(41); }\n',
  );
  execFileSync('git', ['init', '-q', repo]);
  execFileSync('git', ['-C', repo, 'add', '.']);
  execFileSync('git', [
    '-C',
    repo,
    '-c',
    'user.name=Contract',
    '-c',
    'user.email=contract@example.invalid',
    'commit',
    '-qm',
    'fixture',
  ]);

  const client = new Client({ name: 'cgrx-code-mode-contract', version: '1' }, {});
  await client.connect(
    new StdioClientTransport({
      command: binary,
      args: ['serve', '--multi-repo', '--toolset', 'full'],
      env: { ...process.env, CGRX_MEMORY_EMBEDDINGS: 'off' },
    }),
  );

  try {
    const { tools } = await client.listTools();
    assert.deepEqual(
      tools.map((t) => t.name),
      ['execute', 'search', 'describe'],
    );
    const call = async (name, args) => {
      const res = await client.callTool({ name, arguments: args });
      assert.equal(res.isError ?? false, false, `${name} failed: ${JSON.stringify(res)}`);
      assert.ok(res.structuredContent && typeof res.structuredContent === 'object');
      return res.structuredContent;
    };

    const s = await call('search', { query: 'usages' });
    assert.ok(s.methods.some((m) => m.method === 'cgrx.find_usages'));

    const d = await call('describe', { method: 'usages' });
    assert.equal(d.method, 'cgrx.find_usages');
    assert.match(d.typescript, /symbol/);

    const t1 = await call('execute', {
      repo,
      code:
        'const [st, g] = await Promise.all([cgrx.status({brief:true}), cgrx.search({query:"alpha"})]);' +
        'const hit = g.matches[0]; ({ freshness: st.freshness, symbol: hit.symbol, path: hit.path })',
    });
    assert.equal(t1.result.symbol, 'alpha');
    assert.equal(t1.calls, 2);

    const t2 = await call('execute', {
      code:
        'const u = await cgrx.usages({ symbol: hit.symbol, path: hit.path, limit: 10 });' +
        '({ callers: u.usages.map(x => x.source.symbol) })',
    });
    assert.deepEqual(t2.result.callers, ['caller']);
  } finally {
    await client.close();
  }
  console.log('code-mode contract: OK');
} finally {
  fs.rmSync(fixture, { recursive: true, force: true });
}
