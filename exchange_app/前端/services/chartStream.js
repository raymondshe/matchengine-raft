// SocketTask is available on both App-Plus and H5. Each connection is a single immutable topic.
export function streamUrl(base, location, topic, path = '/klines/stream') {
  if (!base) return ''
  const absolute = base.startsWith('/') && location ? location.protocol + '//' + location.host + base : base
  if (!/^https?:\/\//i.test(absolute)) return ''
  const query = Object.entries(topic)
    .map(([k, v]) => k + '=' + encodeURIComponent(v))
    .join('&')
  return absolute.replace(/^http/i, 'ws') + path + (query ? '?' + query : '')
}

function candleMessage(msg, topic, revision) {
  if (
    msg.interval !== topic.interval ||
    !Number.isSafeInteger(msg.revision) ||
    msg.revision < 1 ||
    !['ledger', 'exchange-ws', 'upstream-http'].includes(msg.transport)
  )
    throw Error('行情订阅不一致')
  if (msg.event === 'heartbeat') {
    if (revision !== msg.revision) throw Error('行情序号不一致')
  } else {
    if (msg.event !== 'snapshot' && msg.event !== 'update') throw Error('行情消息无效')
    if (revision !== null && msg.revision <= revision) return null
    if (
      (msg.event === 'update' && (!revision || msg.revision !== revision + 1)) ||
      !Array.isArray(msg.rows) ||
      msg.rows.length > 320
    )
      throw Error('需要重新同步行情')
  }
  return msg.transport
}

export function chartSubscription({
  url,
  topic,
  connect,
  receive,
  state,
  validate = candleMessage,
  now = Date.now,
  random = Math.random
}) {
  let generation = 0,
    socket,
    deadline = 0,
    next = 0,
    revision = null,
    failures = 0,
    stopped = false
  function detach() {
    generation++
    const old = socket
    socket = null
    revision = null
    try {
      old?.close({ code: 1000, reason: 'chart closed' })
    } catch {}
  }
  function drop(code, message) {
    detach()
    const delay =
      code === 451 || code === 429 || code === 418
        ? 60000
        : Math.min(30000, 1000 * 2 ** Math.min(failures++, 5))
    next = now() + delay + Math.floor(random() * delay * 0.2)
    state('fallback', message, code)
  }
  function tick() {
    if (stopped) return
    if (socket) {
      if (now() >= deadline) drop()
      return
    }
    if (!url || now() < next) return
    const token = ++generation
    const current = () => !stopped && token === generation
    const lost = (code, message) => {
      if (current()) drop(code, message)
    }
    deadline = now() + 20000
    state('connecting')
    try {
      const task = connect({ url, success() {}, fail: () => lost() })
      if (!current()) {
        try {
          task?.close({ code: 1000 })
        } catch {}
        return
      }
      socket = task
      task.onError(() => lost())
      task.onClose(() => lost())
      task.onMessage(({ data }) => {
        if (!current()) return
        try {
          const msg = JSON.parse(data)
          if (msg.event === 'unavailable') return lost(msg.code, msg.error)
          if (msg.source !== topic.source || msg.symbol !== topic.symbol) return lost()
          const mode = validate(msg, topic, revision)
          if (!mode) return
          receive(msg)
          revision = msg.revision
          deadline = now() + 26000
          failures = 0
          state(mode)
        } catch {
          lost()
        }
      })
    } catch {
      lost()
    }
  }
  tick()
  return {
    get healthy() {
      return revision !== null
    },
    tick,
    stop() {
      stopped = true
      detach()
    }
  }
}
