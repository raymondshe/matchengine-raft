import { sameAccountCursor, validAccountCursor } from '../utils/accountUpdates.js'

// Only a proof for this server-generated challenge crosses the socket. Login
// credentials use the normal device-bound HTTPS request and stay out of its URL.
export function accountSubscription({
  url,
  owner,
  cursor,
  connect,
  authorize,
  apply,
  reload,
  status,
  now = Date.now,
  random = Math.random
}) {
  let socket = null,
    generation = 0,
    failures = 0,
    retry = 0,
    deadline = 0,
    stopped = false,
    restoring = false
  function detach() {
    generation++
    const old = socket
    socket = null
    try {
      old?.close({ code: 1000, reason: 'account closed' })
    } catch {}
  }
  function lost(resync = false, code = 0) {
    if (stopped) return
    detach()
    const g = generation
    const delay = code === 429 ? 30000 : Math.min(30000, 1000 * 2 ** Math.min(failures++, 5))
    retry = now() + delay + Math.floor(random() * delay * 0.25)
    status(resync ? 'resync' : 'fallback')
    if (resync) {
      restoring = true
      Promise.resolve()
        .then(reload)
        .catch(() => {})
        .finally(() => {
          if (g === generation) {
            restoring = false
          }
        })
    }
  }
  function tick() {
    if (stopped || restoring) return
    if (socket) {
      if (now() >= deadline) lost()
      return
    }
    if (!url || now() < retry || !validAccountCursor(cursor())) return
    const g = ++generation,
      current = () => !stopped && g === generation
    let phase = 'challenge',
      wire = null
    deadline = now() + 16000
    status('connecting')
    try {
      const task = connect({
        url,
        success() {},
        fail: () => {
          if (current()) lost()
        }
      })
      if (!current()) {
        try {
          task?.close({ code: 1000 })
        } catch {}
        return
      }
      socket = task
      task.onError(() => {
        if (current()) lost()
      })
      task.onClose(() => {
        if (current()) lost()
      })
      task.onMessage(async ({ data }) => {
        if (!current()) return
        try {
          const m = JSON.parse(data)
          if (m.event === 'unavailable') {
            lost(m.code === 401, m.code)
            return
          }
          if (
            phase === 'challenge' &&
            m.event === 'challenge' &&
            typeof m.challenge === 'string' &&
            /^[0-9a-f-]{36}$/.test(m.challenge)
          ) {
            phase = 'authorizing'
            const reply = await authorize(m.challenge)
            if (!current()) return
            wire = cursor()
            if (reply.owner !== owner || !/^[a-f0-9]{64}$/.test(reply.proof) || !validAccountCursor(wire))
              throw Error()
            phase = 'subscribed'
            task.send({
              data: JSON.stringify({ owner, proof: reply.proof, cursor: wire }),
              fail: () => {
                if (current()) lost()
              }
            })
            return
          }
          if (phase !== 'subscribed' || m.owner !== owner || !validAccountCursor(m.cursor)) throw Error()
          if (m.event === 'reset') {
            lost(true)
            return
          }
          if (m.event === 'ready') {
            if (!sameAccountCursor(wire, m.cursor)) throw Error()
          } else if (m.event === 'update' && sameAccountCursor(wire, m.from)) {
            apply(m)
            wire = m.cursor
          } else throw Error()
          deadline = now() + 24000
          failures = 0
          status('live')
        } catch (e) {
          if (current()) lost(true, e?.status)
        }
      })
    } catch {
      if (current()) lost()
    }
  }
  tick()
  return {
    tick,
    stop() {
      stopped = true
      detach()
    }
  }
}
