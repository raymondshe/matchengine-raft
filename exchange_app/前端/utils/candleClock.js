import { duration, nextBucket } from './chart.js'

// Price timestamps can be old even on a healthy connection. Estimate current exchange
// time separately, using the round-trip midpoint and elapsed time on this device.
export function exchangeClock(read, elapsed) {
  let sample = null, pending = null, lastAttempt = -Infinity, retryAt = 0
  function now() {
    if (!sample) return null
    const age = elapsed() - sample.received
    return age >= 0 && age < 60000 ? Math.floor(sample.time + age) : null
  }
  function sync(force = false) {
    if (pending) return pending
    const start = elapsed()
    if (!force && start >= lastAttempt && start < retryAt) return Promise.resolve()
    // A group of charts brought into view at once can share one fresh sample.
    if (force && sample && start >= sample.received && start - sample.received < 250) return Promise.resolve()
    lastAttempt = start
    pending = Promise.resolve().then(read).then(({ serverTime }) => {
      const received = elapsed()
      const roundTrip = received - start
      if (!Number.isSafeInteger(serverTime) || serverTime <= 0 || !(roundTrip >= 0 && roundTrip <= 2000))
        throw Error('交易时钟采样无效')
      sample = { received, time: serverTime + roundTrip / 2 }
      retryAt = received + 30000
    }).catch(() => {
      sample = null
      retryAt = elapsed() + 5000
    }).finally(() => { pending = null })
    return pending
  }
  return { now, sync }
}

export function candleCountdown(open, frame, now) {
  if (!Number.isSafeInteger(open) || !Number.isSafeInteger(now) || open > now || !Object.prototype.hasOwnProperty.call(duration, frame)) return ''
  const end = nextBucket(open, frame)
  if (!(now < end)) return ''
  const seconds = Math.ceil((end - now) / 1000)
  const days = Math.floor(seconds / 86400)
  const clock = [Math.floor(seconds / 60) % 60, seconds % 60]
  if (seconds >= 3600) clock.unshift(Math.floor(seconds / 3600) % 24)
  return (days ? days + '天 ' : '') + clock.map(n => String(n).padStart(2, '0')).join(':')
}
