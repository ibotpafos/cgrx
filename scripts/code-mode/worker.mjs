// Trusted worker. Only JSON and guest handles cross the WebAssembly boundary.
import variant from '@jitl/quickjs-wasmfile-release-sync'
import { newQuickJSWASMModuleFromVariant } from 'quickjs-emscripten-core'
const engine = await newQuickJSWASMModuleFromVariant(variant)

// This closure lives entirely inside QuickJS. There are no host callbacks,
// module loaders, timers, environment, filesystem or networking bindings.
function bridge(program, spec) {
  const { methods, input } = JSON.parse(spec)
  const api = Object.create(null)
  const pending = new Map()
  let out = [],
    serial = 0,
    complete = false,
    result
  for (const [ns, name] of methods) {
    api[ns] ??= Object.create(null)
    api[ns][name] = (args = {}) =>
      new Promise((resolve) => {
        if (++serial > 12) throw Error('call limit')
        pending.set(serial, resolve)
        out.push({ id: serial, ns, name, args })
      })
  }
  program(api, input).then(
    (value) => {
      complete = true
      result = value
    },
    () => {
      complete = true
    },
  )
  return (replies) => {
    for (const { id, data } of JSON.parse(replies)) {
      pending.get(id)(data)
      pending.delete(id)
    }
    const requests = out
    out = []
    return JSON.stringify({ complete, result, requests, waiting: pending.size })
  }
}

function take(r) {
  if (r.error) {
    r.error.dispose()
    throw Error('guest failure')
  }
  return r.value
}

async function execute({ code, methods, input }) {
  const vm = engine.newContext()
  const rt = vm.runtime
  rt.setMemoryLimit(16 * 1024 * 1024)
  rt.setMaxStackSize(512 * 1024)
  let remaining = 500,
    start = performance.now()
  rt.setInterruptHandler(() => performance.now() - start > remaining)
  const refs = []
  function keep(h) {
    refs.push(h)
    return h
  }
  try {
    const boot = keep(take(vm.evalCode('(' + bridge.toString() + ')')))
    const program = keep(take(vm.evalCode('(async (api,input)=>{"use strict";\n' + code + '\n})')))
    const spec = keep(vm.newString(JSON.stringify({ methods, input })))
    const step = keep(take(vm.callFunction(boot, vm.undefined, program, spec)))
    let deliveries = []
    for (let i = 0; i < 32; i++) {
      const arg = vm.newString(JSON.stringify(deliveries))
      let state
      try {
        state = take(vm.callFunction(step, vm.undefined, arg)).consume((h) =>
          JSON.parse(vm.getString(h)),
        )
      } finally {
        arg.dispose()
      }
      deliveries = []
      if (state.complete) {
        if (state.waiting || state.result === undefined)
          throw Error('missing result or unawaited calls')
        return state.result
      }
      if (state.requests.length) {
        remaining -= performance.now() - start
        if (remaining <= 0 || JSON.stringify(state.requests).length > 65536) throw Error('limit')
        deliveries = await new Promise((resolve) => {
          process.once('message', resolve)
          process.send({ requests: state.requests })
        })
        start = performance.now()
      }
      const jobs = take(rt.executePendingJobs(1000))
      if (jobs === 1000) throw Error('job limit')
    }
    throw Error('pending promise')
  } finally {
    for (const ref of refs.reverse()) ref.dispose()
    vm.dispose()
  }
}

process.on('message', async function start(spec) {
  if (!spec.code) return
  try {
    const result = await execute(spec)
    if (JSON.stringify(result).length > 262144) throw Error('oversize')
    process.send({ result })
  } catch {
    process.send({ error: 'guest_error_or_limit' })
  }
})
process.on('disconnect', () => process.exit(0))
