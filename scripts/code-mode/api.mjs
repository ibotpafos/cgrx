import { Client } from '@modelcontextprotocol/sdk/client/index.js'
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js'
import { isAbsolute } from 'node:path'

const allowed = new Set(
  (
    'status orient expand search_graph get_outline get_code_snippet find_usages trace_path ' +
    'get_architecture check_index_coverage get_quality_index_status analyze_change_impact scan_risks ' +
    'prepare_task_context prepare_change_plan prepare_edit_bundle diagnose_failure prepare_fix review_change ' +
    'find_implementation_examples generate_test_plan memory_recall verify_intent predict_breakage self_healing run_task validate_change'
  ).split(' '),
)
const writes = new Set([
  'memory_record',
  'memory_update',
  'memory_forget',
  'validate_change',
  'run_task',
])
const id = (s) =>
  typeof s === 'string' &&
  /^[A-Za-z_][A-Za-z0-9_]{0,78}$/.test(s) &&
  !['__proto__', 'constructor', 'prototype'].includes(s)
const quote = JSON.stringify

function type(s, depth = 0) {
  if (!s || depth > 7) return 'unknown'
  if (s.enum) return s.enum.map((v) => quote(v)).join(' | ') || 'never'
  const members = s.oneOf || s.anyOf
  if (members && !s.properties) return members.map((t) => type(t, depth + 1)).join(' | ')
  if (Array.isArray(s.type)) return s.type.map((t) => type({ type: t }, depth + 1)).join(' | ')
  if (s.type === 'array') return 'Array<' + type(s.items, depth + 1) + '>'
  if (s.type === 'object' || s.properties) {
    if (!s.properties) return 'Record<string, unknown>'
    return (
      '{ ' +
      Object.entries(s.properties)
        .map(([k, v]) => quote(k) + (s.required?.includes(k) ? '' : '?') + ': ' + type(v, depth + 1))
        .join('; ') +
      ' }'
    )
  }
  return s.type === 'integer'
    ? 'number'
    : ['string', 'boolean', 'number', 'null'].includes(s.type)
      ? s.type
      : 'unknown'
}

function method(ns, t, effect) {
  const schema = structuredClone(t.inputSchema)
  if (ns === 'cgrx') {
    delete schema.properties.repo
    schema.required = schema.required?.filter((k) => k !== 'repo')
    if (!effect) {
      for (const k of ['run', 'remember', 'intelligence']) delete schema.properties[k]
      if (schema.properties.include_memory) schema.properties.include_memory = { enum: [false] }
    }
  }
  const signature =
    quote(t.name) +
    '(args' +
    (schema.required?.length ? '' : '?') +
    ': ' +
    type(schema) +
    '): Promise<' +
    type(t.outputSchema) +
    '>'
  return { method: ns + '.' + t.name, description: t.description || '', effect, typescript: signature }
}

export class API {
  methods = new Map()
  clients = new Map()
  async connect(cfg) {
    const { binary, repo, socket, reads, effects = [], external = {} } = cfg
    const sources = new Map([
      [
        'cgrx',
        {
          command: socket && cfg.connector ? cfg.connector : binary,
          args: socket
            ? ['connect', socket]
            : ['serve', '--multi-repo', '--toolset', 'full', '--response-profile', 'full'],
          reads,
          effects,
        },
      ],
    ])
    for (const [ns, s] of Object.entries(external)) {
      if (!id(ns) || ns === 'cgrx') throw Error('Invalid connector name')
      sources.set(ns, s)
    }
    for (const [ns, s] of sources) {
      if (!isAbsolute(s.command)) throw Error('Expected absolute executable')
      const client = new Client({ name: 'cgrx-code-mode', version: '1' })
      this.clients.set(ns, client)
      await client.connect(
        new StdioClientTransport({ command: s.command, args: s.args || [], stderr: 'ignore' }),
      )
      const configured = new Set([...(s.reads || []), ...(s.effects || [])])
      if (configured.size !== (s.reads || []).length + (s.effects || []).length)
        throw Error('Duplicate grants')
      let cursor
      for (let page = 0; page < 16; page++) {
        const batch = await client.listTools({ cursor })
        for (const t of batch.tools) {
          if (!configured.delete(t.name)) continue
          const effect = s.effects?.includes(t.name) ?? false
          if (!id(t.name) || (ns === 'cgrx' && !(effect ? writes : allowed).has(t.name)))
            throw Error('Unsupported grant')
          const spec = method(ns, t, effect)
          this.methods.set(spec.method, spec)
        }
        cursor = batch.nextCursor
        if (!cursor) break
      }
      if (configured.size) throw Error('Unavailable configured methods: ' + [...configured].join(', '))
    }
    this.repo = repo
  }
  search(query) {
    const terms = query
      .toLowerCase()
      .split(/[\s._-]+/)
      .filter(Boolean)
    return [...this.methods.values()]
      .map(({ method, description, effect }) => ({
        method,
        effect,
        score: terms.reduce(
          (n, t) =>
            n + (method.toLowerCase().includes(t) ? 3 : description.toLowerCase().includes(t) ? 1 : 0),
          0,
        ),
      }))
      .filter((r) => r.score || !terms.length)
      .sort((a, b) => b.score - a.score)
  }
  declarations() {
    return (
      'interface CodeAPI {\n' +
      [...this.clients.keys()]
        .map(
          (ns) =>
            '  ' +
            quote(ns) +
            ': {\n' +
            [...this.methods.values()]
              .filter((m) => m.method.startsWith(ns + '.'))
              .map((m) => '    ' + m.typescript)
              .join('\n') +
            '\n  }',
        )
        .join('\n') +
      '\n}\ndeclare const api: CodeAPI;\ndeclare const input: unknown;\n'
    )
  }
  async call({ ns, name, args }, authorize, signal, repo = this.repo) {
    const spec = this.methods.get(ns + '.' + name)
    if (!spec || !id(ns) || !id(name) || !args || typeof args !== 'object' || Array.isArray(args))
      throw Error('denied')
    if (ns === 'cgrx') {
      if (
        'repo' in args ||
        'remember' in args ||
        'intelligence' in args ||
        ('run' in args && !spec.effect)
      )
        throw Error('denied')
      if (
        [
          'prepare_task_context',
          'prepare_change_plan',
          'prepare_edit_bundle',
          'diagnose_failure',
          'prepare_fix',
          'find_implementation_examples',
        ].includes(name)
      ) {
        if (args.include_memory) throw Error('denied')
        args.include_memory = false
      }
      args.repo = repo
    }
    signal.throwIfAborted()
    if (spec.effect) authorize(spec.method, args)
    const r = await this.clients
      .get(ns)
      .callTool({ name, arguments: args }, undefined, { signal, timeout: 30000 })
    if (r.isError) throw Error('tool_failed')
    if (r.structuredContent) return r.structuredContent
    if (!r.content?.length || r.content.some((x) => x.type !== 'text')) throw Error('non_text_result')
    return r.content.map((x) => x.text)
  }
  async close() {
    await Promise.allSettled([...this.clients.values()].map((c) => c.close()))
  }
}
