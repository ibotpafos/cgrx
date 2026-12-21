import { Client } from '@modelcontextprotocol/sdk/client/index.js'
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js'
import { readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { execFileSync } from 'node:child_process'
import assert from 'node:assert/strict'

const D = resolve(process.argv[2])
const report = {}
async function connect(command, args) {
  const c = new Client({ name: 'benchmark', version: '1' })
  await c.connect(new StdioClientTransport({ command, args }))
  return c
}
const filter = (s, g, o, input) => {
  const hits = g.rows.filter(
    (row) =>
      row[g.cols.indexOf('symbol')] === input.symbol && row[g.cols.indexOf('path')] === input.path,
  )
  return {
    at: s.at,
    freshness: s.freshness,
    consistent: s.at === g.at && g.at === o.at,
    matches: hits.map((r) => ({
      name: r[0],
      file: r[1],
      start: r[2],
      end: r[3],
      callers: r[4],
      callees: r[5],
    })),
    outline: o.rows.map((r) => r[0]),
    gaps: g.gaps,
    partial: !!(s.more || g.more || o.more || g.page.has_more),
  }
}
for (const [proj, path, symbol, component] of JSON.parse(readFileSync(join(D, 'bench.json')))) {
  const cfg = join(D, proj + '.json'),
    { repo, binary, socket } = JSON.parse(readFileSync(cfg))
  const direct = await connect(binary, ['connect', socket])
  const cm = await connect(process.execPath, [resolve('server.mjs'), cfg])
  try {
    const result = (report[proj] = { rows: [] })
    const tok = (items) =>
      execFileSync(binary, ['count-text'], {
        input: items.map((x) => JSON.stringify(x)).join('\n') + '\n',
        encoding: 'utf8',
      })
        .trim()
        .split('\n')
        .map(Number)
    const list1 = (await direct.listTools()).tools,
      list2 = (await cm.listTools()).tools
    const allowed = JSON.parse(readFileSync(cfg)).reads
    result.schemas = tok(
      [list1.filter((t) => allowed.includes(t.name)), list1, list2].map((x) => JSON.stringify(x)),
    )
    const input = { path, symbol }
    const calls = [
      { name: 'search_graph', arguments: { query: symbol, limit: 20 } },
      { name: 'get_outline', arguments: { path } },
    ]
    const code =
      'const s=await api.cgrx.status({brief:true}); const [g,o]=await Promise.all([api.cgrx.search_graph({query:input.symbol,limit:20}),api.cgrx.get_outline({path:input.path})]);return (' +
      filter.toString() +
      ')(s,g,o,input)'
    const raw = readFileSync(join(repo, path))
    const workflow = 'inspect' + Date.now()
    const send = async (client, name, args, log) => {
      const req = { name, arguments: args }
      const r = await client.callTool(req)
      const text = r.content[0].text
      assert(!r.isError, text.slice(0, 120))
      log.push(JSON.stringify(req), text)
      return r.structuredContent ?? JSON.parse(text)
    }
    const discovery = []
    await send(cm, 'search', { query: 'graph' }, discovery)
    await send(cm, 'describe', { method: 'cgrx.search_graph' }, discovery)
    result.discovery = tok(discovery).reduce((a, b) => a + b)
    const save = [],
      saved = await send(cm, 'execute', { code, input, saveAs: workflow }, save)
    result.save = tok(save).reduce((a, b) => a + b)
    assert.equal(saved.saved, workflow)
    const modes = ['classic', 'batch', 'code', 'saved']
    for (let i = 0; i < 8; i++) {
      for (const mode of [...modes.slice(i % 4), ...modes.slice(0, i % 4)]) {
        const log = [],
          t = performance.now()
        let value
        if (mode === 'classic') {
          const s = await send(direct, 'status', { repo, brief: true }, log)
          const g = await send(direct, 'search_graph', { repo, ...calls[0].arguments }, log)
          const o = await send(direct, 'get_outline', { repo, path }, log)
          value = filter(s, g, o, input)
        } else if (mode === 'batch') {
          const b = await send(direct, 'batch', { repo, calls }, log)
          assert.equal(b.errors.length, 0)
          value = filter(b.status, ...b.results, input)
        } else {
          const answer = await send(
            cm,
            'execute',
            mode === 'code' ? { code, input } : { workflow, input },
            log,
          )
          assert.equal(answer.calls, 3)
          value = answer.result
        }
        const ms = performance.now() - t
        assert.equal(value.consistent, true)
        assert.equal(value.freshness, 'WATCHED')
        assert.equal(value.matches.length, 1)
        assert.equal(raw.subarray(value.matches[0].start, value.matches[0].end).toString(), symbol)
        assert(value.outline.includes(symbol))
        assert.deepEqual(value, saved.result)
        if (i >= 2)
          result.rows.push({
            mode,
            ms: +ms.toFixed(2),
            tokens: tok(log).reduce((a, b) => a + b),
            calls: log.length / 2,
          })
      }
    }
    if (component) {
      const ui = await send(
        cm,
        'execute',
        {
          input: { component },
          code: 'const d=await api.ui.ui_find_source({origin:"react",component:input.component}); if(d.status!=="candidate")return {status:d.status};const hit=d.matches[0]; const g=await api.cgrx.get_outline({path:hit.path});return {line:hit.line,found:g.rows.some(r=>r[0]===input.component)}',
        },
        [],
      )
      assert.equal(ui.result.found, true)
      result.ui = ui.result
    }
    result.partial = saved.result.partial
    console.log(proj, result.rows.length, result.schemas, result.ui, result.partial)
    writeFileSync(join(D, 'mode-results.json'), JSON.stringify(report, null, 2))
  } finally {
    await cm.close()
    await direct.close()
  }
}
