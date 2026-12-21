import { Server } from '@modelcontextprotocol/sdk/server/index.js'
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js'
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js'
import { createHash, randomUUID } from 'node:crypto'
import { fork, spawn } from 'node:child_process'
import {
  readFileSync,
  writeFileSync,
  mkdirSync,
  realpathSync,
  lstatSync,
  unlinkSync,
  readdirSync,
} from 'node:fs'
import { join, isAbsolute } from 'node:path'
import { createInterface } from 'node:readline'
import { API } from './api.mjs'

process.umask(0o077)
const config = JSON.parse(readFileSync(process.argv[2], 'utf8'))
const multi = 'repos' in config
const roots = multi ? config.repos : [config.repo]
if (
  !Array.isArray(roots) ||
  !roots.length ||
  roots.length > 32 ||
  !roots.every(isAbsolute) ||
  !isAbsolute(config.binary) ||
  !isAbsolute(config.store)
)
  throw Error('Use absolute paths')
if (
  multi &&
  ('repo' in config ||
    config.effects?.length ||
    Object.keys(config.external ?? {}).length ||
    config.reads.some((name) => ['memory_recall', 'validate_change', 'run_task'].includes(name)))
)
  throw Error('Multi-root mode only supports CGRX reads')
if (!multi) config.repo = realpathSync(config.repo)
const digest = (data) => createHash('sha256').update(JSON.stringify(data)).digest('hex')
const dir = join(config.store, digest(config))
function privateDir(dir) {
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const info = lstatSync(dir)
  if (!info.isDirectory() || info.uid !== process.getuid() || info.mode & 0o077)
    throw Error('Private store required')
}
privateDir(dir)
const approval = (hash) => join(dir, hash + '.once')
if (process.argv[3] === '--approve') {
  const hash = process.argv[4]
  if (!/^[a-f0-9]{64}$/.test(hash)) throw Error('Expected request digest')
  writeFileSync(approval(hash), '', { flag: 'wx' })
  process.exit(0)
}

const api = new API()
try {
  await api.connect(config)
} catch (e) {
  await api.close()
  throw e
}
if (process.argv[3] === '--types') {
  process.stdout.write(api.declarations())
  await api.close()
  process.exitCode = 0
} else {
  await serve()
}

function tool(name, description, properties, required = []) {
  return {
    name,
    description,
    inputSchema: { type: 'object', properties, required, additionalProperties: false },
  }
}
function workflow(name, dir) {
  if (typeof name !== 'string' || !/^[a-zA-Z0-9_-]{1,48}$/.test(name)) throw Error('invalid_workflow')
  return join(dir, name + '.js')
}
function raw(value) {
  return JSON.stringify(value)
}

async function serve() {
  const server = new Server({ name: 'cgrx-code-mode', version: '1' }, { capabilities: { tools: {} } })
  const tools = [
    tool(
      'search',
      'Find allowed methods or saved workflows by keyword.',
      { query: { type: 'string' } },
      ['query'],
    ),
    tool(
      'describe',
      'Get TypeScript argument and result types for one method.',
      { method: { type: 'string' } },
      ['method'],
    ),
    tool(
      'execute',
      'Async JS body: return await api.cgrx.status({brief:true}). Use input, await calls. Choose code, workflow or handle. Check partial and truncated.',
      {
        code: { type: 'string' },
        workflow: { type: 'string' },
        saveAs: { type: 'string' },
        input: {},
        keep: { type: 'boolean' },
        from: { type: 'string' },
        handle: { type: 'string' },
        offset: { type: 'integer', minimum: 0 },
        budget: { type: 'integer', minimum: 256, maximum: 4000 },
      },
    ),
  ]
  if (multi)
    for (const item of tools) {
      item.inputSchema.properties.repo = {
        type: 'string',
        description: 'Exact registered absolute worktree root',
      }
      item.inputSchema.required.push('repo')
    }
  const counter = spawn(config.binary, ['count-text'], { stdio: ['pipe', 'pipe', 'ignore'], env: {} })
  counter.stdin.on('error', () => counter.kill())
  const lines = createInterface({ input: counter.stdout })[Symbol.asyncIterator]()
  async function count(text) {
    counter.stdin.write(raw(text) + '\n')
    const { value } = await lines.next()
    if (!/^\d+$/.test(value)) throw Error('tokenizer_failed')
    return Number(value)
  }
  let worker,
    busy = false
  const sessions = new Map()
  // Dispatch is serialized by the busy guard below.
  let pages, seen
  function retain(text) {
    const handle = randomUUID()
    pages.set(handle, text)
    if (pages.size > 4) pages.delete(pages.keys().next().value)
    return handle
  }
  async function page(data, budget, offset = 0, handle) {
    const text = raw(data)
    if (!handle && (await count(text)) <= budget) return data
    if (!handle) handle = retain(text)
    const source = pages.get(handle)
    if (!source || !Number.isSafeInteger(offset) || offset < 0 || offset >= source.length)
      throw Error('invalid_page')
    const original = JSON.parse(source)
    let length = Math.min(source.length - offset, 4 * budget)
    while (length > 0) {
      const next = offset + length
      const part = {
        handle,
        offset,
        truncated: true,
        next: next < source.length ? next : null,
        json: source.slice(offset, next),
        partial: original.partial ?? false,
        error: original.error,
      }
      if ((await count(raw(part))) <= budget) return part
      length = Math.floor(length * 0.7)
    }
    throw Error('budget_too_small')
  }

  function run(code, input, signal, repo) {
    if (!worker?.connected) {
      const file = join(import.meta.dirname, 'worker.mjs')
      worker = fork(file, [], {
        env: {},
        cwd: import.meta.dirname,
        stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
        execArgv: [
          '--permission',
          '--allow-fs-read=' + file,
          '--allow-fs-read=' + join(import.meta.dirname, 'emscripten-module.wasm'),
          '--allow-fs-read=' + join(import.meta.dirname, 'node_modules'),
          '--max-old-space-size=96',
        ],
      })
    }
    const child = worker
    const timeout = AbortSignal.timeout(45000)
    const stop = AbortSignal.any([signal, timeout])
    let calls = 0,
      total = 0,
      effects = 0,
      partial = false
    const approved = []
    return new Promise((resolve) => {
      let done = false
      function finish(value, kill = false) {
        if (done) return
        done = true
        child.off('message', onMessage)
        child.off('exit', lost)
        child.off('error', lost)
        stop.removeEventListener('abort', cancel)
        if (kill) {
          worker = undefined
          child.kill('SIGKILL')
        }
        resolve({
          ...value,
          calls,
          partial: partial || !!value.error,
          ...(effects ? { effects, approved } : {}),
        })
      }
      function cancel() {
        finish({ error: 'cancelled_or_timed_out' }, true)
      }
      function lost() {
        finish({ error: 'worker_failed' }, true)
      }
      function authorize(method, args) {
        if (effects) throw Error('one_effect_per_run')
        const hash = digest([config, code, input, method, args])
        try {
          unlinkSync(approval(hash))
        } catch {
          const e = Error('approval_required')
          e.request = { digest: hash, method, arguments: args }
          throw e
        }
        effects++
        approved.push(method)
      }
      async function onMessage(message) {
        if (done) return
        if (message.error) return finish({ error: message.error }, true)
        if ('result' in message) return finish({ result: message.result })
        if (!Array.isArray(message.requests) || calls + message.requests.length > 12)
          return finish({ error: 'call_limit' }, true)
        const replies = []
        try {
          for (const req of message.requests) {
            if (done) return
            calls++
            const data = await api.call(req, authorize, stop, repo)
            if (done) return
            total += Buffer.byteLength(raw(data))
            if (total > 2 * 1024 * 1024) throw Error('intermediate_limit')
            partial ||= !!(
              data.partial ||
              data.truncated ||
              data.more ||
              data.page?.has_more ||
              data.errors?.length ||
              data.status === 'inconclusive' ||
              data.status === 'partial'
            )
            replies.push({ id: req.id, data })
          }
          if (!done) child.send(replies)
        } catch (e) {
          finish(
            e.request
              ? { error: 'approval_required', ...e.request }
              : {
                  error: [
                    'denied',
                    'tool_failed',
                    'one_effect_per_run',
                    'intermediate_limit',
                    'non_text_result',
                  ].includes(e.message)
                    ? e.message
                    : 'upstream_error',
                },
            true,
          )
        }
      }
      child.on('message', onMessage)
      child.once('error', lost)
      child.once('exit', lost)
      stop.addEventListener('abort', cancel, { once: true })
      if (stop.aborted) return cancel()
      child.send({ code, input, methods: [...api.methods.keys()].map((m) => m.split('.')) })
    })
  }
  async function dispatch(name, a, signal) {
    const repo = multi ? a.repo : config.repo
    if (!multi && 'repo' in a) throw Error('invalid_repo')
    if (multi && (!roots.includes(repo) || realpathSync(repo) !== repo)) throw Error('invalid_repo')
    const folder = multi ? join(dir, digest(repo)) : dir
    if (multi) privateDir(folder)
    if (!sessions.has(repo)) sessions.set(repo, { pages: new Map(), seen: new Set() })
    ;({ pages, seen } = sessions.get(repo))
    if (name === 'search') {
      if (typeof a.query !== 'string' || a.query.length > 256) throw Error('invalid_query')
      const matches = api.search(a.query)
      const workflows = readdirSync(folder)
        .filter((n) => n.endsWith('.js') && n.includes(a.query))
        .map((n) => n.slice(0, -3))
      return page(
        {
          methods: matches.slice(0, 12),
          workflows: workflows.slice(0, 12),
          truncated: matches.length > 12 || workflows.length > 12,
        },
        800,
      )
    }
    if (name === 'describe') {
      const spec = api.methods.get(a.method)
      if (!spec) throw Error('unknown_method')
      return page(spec, 1200)
    }
    if (name !== 'execute') throw Error('unknown_tool')
    const budget = a.budget ?? 800
    if (!Number.isInteger(budget) || budget < 256 || budget > 4000) throw Error('invalid_budget')
    if (['code', 'workflow', 'handle'].filter((k) => k in a).length !== 1)
      throw Error('choose_one_source')
    if ('handle' in a) {
      if (!pages.has(a.handle)) throw Error('invalid_page')
      return page(null, budget, a.offset ?? 0, a.handle)
    }
    let code = a.code
    if ('workflow' in a) {
      const f = workflow(a.workflow, folder)
      const stat = lstatSync(f)
      if (!stat.isFile() || stat.size > 16384) throw Error('invalid_workflow')
      code = readFileSync(f, 'utf8')
    }
    if (
      typeof code !== 'string' ||
      !code.trim() ||
      Buffer.byteLength(code) > 16384 ||
      Buffer.byteLength(raw(a.input ?? null)) > 32768
    )
      throw Error('invalid_program')
    const save = 'saveAs' in a ? workflow(a.saveAs, folder) : null
    if (save && (!a.code || readdirSync(folder).includes(a.saveAs + '.js')))
      throw Error('workflow_exists')
    let input = a.input ?? null,
      inherited = false
    if ('from' in a) {
      if ('input' in a || !pages.has(a.from)) throw Error('invalid_input_handle')
      const prior = JSON.parse(pages.get(a.from))
      if (!('result' in prior) || prior.error) throw Error('invalid_input_handle')
      input = prior.result
      inherited = prior.partial
    }
    if ('keep' in a && typeof a.keep !== 'boolean') throw Error('invalid_keep')
    const response = await run(code, input, signal, repo)
    response.partial ||= inherited
    if (!response.error && !response.effects && a.code && !save) {
      const hash = digest(code)
      if (seen.has(hash)) response.suggestSave = true
      seen.add(hash)
      if (seen.size > 64) seen.delete(seen.values().next().value)
    }
    if (save && !response.error) {
      try {
        writeFileSync(save, code, { flag: 'wx' })
        response.saved = a.saveAs
      } catch {
        response.saveError = true
      }
    }
    if (response.error && !response.digest) return response
    if (a.keep === true && !response.error) {
      const handle = retain(raw(response))
      delete response.result
      return { ...response, handle }
    }
    return page(response, budget)
  }
  function answer(value) {
    return { content: [{ type: 'text', text: raw(value) }], isError: !!value.error }
  }
  server.setRequestHandler(ListToolsRequestSchema, () => ({ tools }))
  server.setRequestHandler(CallToolRequestSchema, async ({ params }, extra) => {
    if (busy) return answer({ error: 'busy' })
    busy = true
    try {
      return answer(await dispatch(params.name, params.arguments ?? {}, extra.signal))
    } catch (e) {
      return answer({ error: /^[a-z_]+$/.test(e.message) ? e.message : 'invalid_request' })
    } finally {
      busy = false
    }
  })
  server.onclose = () => {
    worker?.kill()
    counter.kill()
    void api.close()
  }
  await server.connect(new StdioServerTransport())
}
