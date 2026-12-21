import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync, rmSync, mkdirSync, realpathSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { execFileSync } from 'node:child_process'
import { Client } from '@modelcontextprotocol/sdk/client/index.js'
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js'

const bin = resolve(process.env.CGRX_TEST_BINARY || '../../target/release/cgrx')
const node = process.execPath
const server = resolve('server.mjs')

test('multi-root bridge isolates roots, results and workflows', async (t) => {
  // macOS may expose TMPDIR through /var or /tmp symlinks.
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'cm-multi-')))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const repos = ['alpha', 'beta'].map((name) => {
    const root = join(dir, name)
    mkdirSync(root)
    const git = (...args) => execFileSync('git', args, { cwd: root })
    git('init', '-q')
    writeFileSync(join(root, 'file.ts'), 'export function ' + name + '(){return 1}')
    git('add', '.')
    git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'fixture')
    return root
  })
  const cfg = join(dir, 'config.json')
  writeFileSync(
    cfg,
    JSON.stringify({ repos, binary: bin, store: join(dir, 'state'), reads: ['search_graph'] }),
  )
  const c = new Client({ name: 'test', version: '1' })
  await c.connect(new StdioClientTransport({ command: node, args: [server, cfg] }))
  t.after(() => c.close())
  async function run(args) {
    return JSON.parse((await c.callTool({ name: 'execute', arguments: args })).content[0].text)
  }
  const code = 'return (await api.cgrx.search_graph({query:input})).matches[0].symbol'
  assert.ok((await run({ code })).error)
  assert.ok((await run({ code, repo: dir })).error)
  const a = await run({ code, input: 'alpha', repo: repos[0], keep: true, saveAs: 'lookup' })
  assert.ok(a.handle, a.error)
  assert.equal((await run({ code, input: 'beta', repo: repos[1] })).result, 'beta')
  assert.ok((await run({ repo: repos[1], workflow: 'lookup', input: 'beta' })).error)
  assert.ok((await run({ repo: repos[1], handle: a.handle })).error)
  assert.ok((await run({ repo: repos[1], from: a.handle, code: 'return input' })).error)
  assert.equal((await run({ repo: repos[0], from: a.handle, code: 'return input' })).result, 'alpha')
})

test('Code Mode stdio, discovery, isolation, limits, workflow and approval', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'cm-test-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const repo = join(dir, 'repo'),
    config = join(dir, 'config.json')
  mkdirSync(repo)
  const git = (...args) => execFileSync('git', args, { cwd: repo })
  git('init', '-q')
  writeFileSync(join(repo, 'main.ts'), 'export function total() { return 7 }\n')
  git('add', '.')
  git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'fixture')
  writeFileSync(
    config,
    JSON.stringify({
      repo,
      binary: bin,
      store: join(dir, 'state'),
      reads: ['status', 'search_graph', 'prepare_task_context'],
      external: {
        demo: { command: node, args: [resolve('fixture.mjs')], reads: ['echo'], effects: ['update'] },
      },
    }),
  )
  const connect = async () => {
    const c = new Client({ name: 'test', version: '1' })
    await c.connect(new StdioClientTransport({ command: node, args: [server, config] }))
    t.after(() => c.close())
    return c
  }
  const client = await connect()
  assert.deepEqual(
    (await client.listTools()).tools.map((t) => t.name),
    ['search', 'describe', 'execute'],
  )
  async function call(name, args, c = client) {
    const r = await c.callTool({ name, arguments: args })
    return JSON.parse(r.content[0].text)
  }
  const run = (code, extra = {}) => call('execute', { code, ...extra })
  assert.match(JSON.stringify(await call('search', { query: 'graph' })), /search_graph/)
  assert.match((await call('describe', { method: 'cgrx.search_graph' })).typescript, /query/)
  const code =
    'const x=await api.cgrx.search_graph({query: input.name}); return await api.demo.echo({value:x.matches[0].symbol})'
  const first = await run(code, { input: { name: 'total' }, saveAs: 'lookup' })
  assert.equal(first.result.value, 'total')
  assert.equal(first.calls, 2)
  const other = await connect()
  assert.equal(
    (await call('execute', { workflow: 'lookup', input: { name: 'total' } }, other)).result.value,
    'total',
  )
  assert.ok((await run(code, { input: { name: 'total' }, saveAs: 'lookup' })).error)
  assert.ok((await run('return 1', { saveAs: '../bad' })).error)
  const globals = await run(
    'globalThis.secret=1;return [typeof process,typeof fetch,typeof require,typeof WebSocket,typeof Deno]',
  )
  assert.deepEqual(globals.result, Array(5).fill('undefined'))
  assert.equal((await run('return typeof secret')).result, 'undefined')
  const kept = await run('return [2,3,7]', { keep: true })
  assert.ok(kept.handle)
  assert.equal((await run('return input.reduce((a,b)=>a+b)', { from: kept.handle })).result, 12)
  assert.ok((await call('execute', { code: 'return input', from: kept.handle }, other)).error)
  assert.equal((await run('return [2,3,7]')).suggestSave, true)
  assert.ok((await run('return await import("node:fs")')).error)
  assert.ok((await run('return await fetch("https://example.invalid/")')).error)
  assert.ok((await run('return input', { input: 1, from: kept.handle })).error)
  for (const s of [
    'return api.cgrx.status({repo:"/tmp"})',
    'return api.cgrx.memory_forget({})',
    'return api.cgrx.prepare_task_context({task:"total",intelligence:true})',
    'return api.demo.notListed({})',
    'while(true){}',
    'return new Promise(()=>{})',
    'return "x".repeat(40000000)',
    'return Promise.all(Array.from({length:13},()=>api.demo.echo({value:1})))',
  ]) {
    assert.ok((await run(s)).error, s)
  }
  const denied = await run('return await api.demo.update({value:1})')
  assert.equal(denied.error, 'approval_required')
  execFileSync(node, [server, config, '--approve', denied.digest])
  assert.equal((await run('return api.demo.update({value:2})')).error, 'approval_required')
  assert.equal((await run('return await api.demo.update({value:1})')).result.value, 1)
  assert.equal((await run('return await api.demo.update({value:1})')).error, 'approval_required')
  const page = await run('return "длинный текст ".repeat(1000)', { budget: 256 })
  assert.ok(page.truncated && page.next > 0 && page.handle)
  const next = await call('execute', { handle: page.handle, offset: page.next, budget: 256 })
  assert.ok(next.next > page.next)
  assert.ok((await call('execute', { handle: page.handle, offset: page.next }, other)).error)
  assert.ok((await run('return await api.demo.echo({value:"partial"})')).partial)
  const cached = await run('return await api.demo.echo({value:"partial"})', { keep: true })
  assert.equal((await run('return 3', { from: cached.handle })).partial, true)
  assert.equal((await run('return [1,2,3]')).result.length, 3)
  assert.equal(
    (await run('return Promise.all([api.demo.echo({value:2}),api.demo.echo({value:7})])')).calls,
    2,
  )
  assert.equal((await run('return api.cgrx.status({repo:"/different"})')).error, 'denied')
  assert.equal((await run('return 42')).result, 42)
  assert.match(
    execFileSync(node, [server, config, '--types'], { encoding: 'utf8' }),
    /interface CodeAPI/,
  )
})
