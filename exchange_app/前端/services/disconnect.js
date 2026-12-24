import { shallowRef, watch } from 'vue'
import { liveMode, token, profile, request, refresh } from './platform.js'
import { windows, guardId, validBeat } from '../utils/disconnect.js'

// Only the instance where the customer opted in sends heartbeats. No browser
// storage or background task can automatically keep another tab's guard alive.
export const heartbeat = shallowRef(null)
let job = null,
  timer,
  shown = false
const visible = () => shown && (typeof document === 'undefined' || !document.hidden)
const same = (j) =>
  j === job && liveMode.value && token.value === j.session && profile.value?.user?.id === j.owner
function publish(j, state) {
  heartbeat.value = {
    id: j.id,
    owner: j.owner,
    beat: j.beat,
    deadlineMs: j.deadlineMs,
    offset: j.offset,
    state
  }
}
function schedule(j, delay) {
  clearTimeout(timer)
  if (!same(j) || !visible() || j.pending) return
  timer = setTimeout(() => send(j), delay)
}
export function stopHeartbeat(id) {
  if (id && id !== job?.id) return
  clearTimeout(timer)
  job = null
  heartbeat.value = null
}
function ended(j) {
  if (!same(j)) return
  publish(j, 'ended')
  job = null
  clearTimeout(timer)
  void refresh(false)
}
async function send(j) {
  if (!same(j) || j.pending || !visible()) return
  if (Date.now() + j.offset >= j.deadlineMs) {
    ended(j)
    return
  }
  const seq = j.beat + 1
  j.pending = true
  let retry = 1300
  try {
    const r = await request('/orders/disconnect/beat', 'POST', { id: j.id, beat: seq })
    if (!same(j)) return
    if (!validBeat(j, r)) throw Error('心跳回报不一致')
    j.beat = seq
    j.offset = r.serverMs - Date.now()
    j.deadlineMs = r.deadlineMs
    retry = interval(j)
    publish(j, visible() ? 'online' : 'hidden')
  } catch (e) {
    if (!same(j)) return
    if (e.status === 401 || e.status === 403 || e.status === 422 || Date.now() + j.offset >= j.deadlineMs) {
      ended(j)
      return
    }
    publish(j, 'retry')
  } finally {
    j.pending = false
    if (same(j)) schedule(j, retry)
  }
}
function interval(j) {
  return Math.max(1100, Math.min(30000, Math.floor((j.deadlineMs - Date.now() - j.offset) / 3)))
}
export function startHeartbeat(g, serverMs) {
  if (
    !g?.renewable ||
    g.state !== 'armed' ||
    !guardId(g.id) ||
    g.owner !== profile.value?.user?.id ||
    !windows.includes(g.seconds) ||
    !token.value ||
    !liveMode.value ||
    serverMs >= g.deadlineMs
  )
    return
  stopHeartbeat()
  job = {
    id: g.id,
    owner: g.owner,
    session: token.value,
    beat: g.beat,
    offset: serverMs - Date.now(),
    deadlineMs: g.deadlineMs,
    seconds: g.seconds
  }
  publish(job, visible() ? 'online' : 'hidden')
  schedule(job, interval(job))
}
function visibility() {
  if (!job) return
  clearTimeout(timer)
  if (!same(job)) {
    stopHeartbeat()
    return
  }
  if (!visible()) {
    publish(job, 'hidden')
    return
  }
  if (Date.now() + job.offset >= job.deadlineMs) {
    ended(job)
    return
  }
  schedule(job, Math.max(60, job.deadlineMs - job.seconds * 1000 + 1100 - Date.now() - job.offset))
}
export function guardForeground(v) {
  shown = v
  visibility()
}
if (typeof document !== 'undefined' && document.addEventListener)
  document.addEventListener('visibilitychange', visibility)
watch(
  [token, liveMode, () => profile.value?.user?.id],
  () => {
    if (job && !same(job)) stopHeartbeat()
  },
  { flush: 'sync' }
)
