export const businessStates = { open: '营业中', break: '休息中', closed: '已打烊' }
export const businessActions = {
  break: '休息一小时',
  resume: '提前恢复营业',
  close: '立即打烊',
  open: '开门营业',
  schedule: '设置营业时间',
  break_end: '休息到期打烊',
  hours_end: '营业时段结束'
}
export const weekdays = ['周一', '周二', '周三', '周四', '周五', '周六', '周日']
export const businessZones = [
  'Asia/Shanghai',
  'UTC',
  'Asia/Hong_Kong',
  'Asia/Tokyo',
  'Asia/Singapore',
  'Asia/Kolkata',
  'Asia/Dubai',
  'Europe/London',
  'Europe/Paris',
  'America/New_York',
  'America/Los_Angeles',
  'Pacific/Auckland'
]
const decimal = (v) => typeof v === 'string' && /^\d+(?:\.\d{1,8})?$/.test(v)
const revision = (v) => typeof v === 'string' && /^(0|[1-9]\d*)$/.test(v)
export function minuteText(m) {
  return String(Math.floor(m / 60)).padStart(2, '0') + ':' + String(m % 60).padStart(2, '0')
}
export function businessSpan(span) {
  if (!span) return '休息'
  const [start, end] = span
  return minuteText(start) + ' 至 ' + minuteText(end) + (end < start ? '（次日）' : '')
}
function minute(s, end) {
  if (typeof s !== 'string' || (!/^([01]\d|2[0-3]):[0-5]\d$/.test(s) && !(end && s === '24:00')))
    throw Error('请输入 HH:mm，例如 09:00 或 18:30')
  const [h, m] = s.split(':').map(Number)
  return h * 60 + m
}
export function scheduleDraft(v) {
  return {
    enabled: !!v,
    zone: v?.zone || 'Asia/Shanghai',
    days: weekdays.map((_, i) => {
      const span = v?.days[i]
      return {
        enabled: v ? !!span : i < 5,
        start: span ? minuteText(span[0]) : '09:00',
        end: span ? minuteText(span[1]) : '18:00'
      }
    })
  }
}
export function scheduleTerms(form) {
  if (!form.enabled) return null
  const zone = String(form.zone || '').trim()
  if (!/^[A-Za-z0-9_+\-/]{1,64}$/.test(zone)) throw Error('请填写营业时区')
  if (!Array.isArray(form.days) || form.days.length !== 7) throw Error('请设置每周七天的时间')
  const days = form.days.map((v) => (v.enabled ? [minute(v.start, false), minute(v.end, true)] : null))
  if (!days.some(Boolean)) throw Error('请至少选择一个营业日')
  days.forEach((s, i) => {
    if (!s) return
    if (s[0] === s[1]) throw Error('全天营业请填写 00:00 至 24:00')
    const next = days[(i + 1) % 7]
    if (s[1] < s[0] && next && s[1] > next[0]) throw Error(weekdays[i] + '跨午夜时段与次日重叠')
  })
  return { zone, days }
}
export function validSchedule(s) {
  if (s === null) return true
  if (!s || typeof s.zone !== 'string' || !Array.isArray(s.days) || s.days.length !== 7) return false
  if (
    !s.days.every(
      (d) =>
        d === null ||
        (Array.isArray(d) &&
          d.length === 2 &&
          d.every(Number.isInteger) &&
          d[0] >= 0 &&
          d[0] < 1440 &&
          d[1] >= 0 &&
          d[1] <= 1440)
    )
  )
    return false
  try {
    return JSON.stringify(scheduleTerms(scheduleDraft(s)).days) === JSON.stringify(s.days)
  } catch {
    return false
  }
}
export function businessAck(item, body, owner) {
  const e = item?.businessEvent
  return (
    !!e &&
    item.owner === owner &&
    e.owner === owner &&
    item.id === e.revision &&
    revision(e.revision) &&
    e.revision !== '0' &&
    e.previous === body.expected &&
    e.action === body.action &&
    Object.prototype.hasOwnProperty.call(businessStates, e.mode) &&
    Number.isSafeInteger(e.atMs) &&
    validSchedule(e.schedule) &&
    (e.action !== 'schedule' || sameSchedule(e.schedule, body.schedule))
  )
}
export function sameSchedule(a, b) {
  return a == null || b == null
    ? a === b
    : a.zone === b.zone && JSON.stringify(a.days) === JSON.stringify(b.days)
}
export function validBusiness(s, owner) {
  return (
    !!s &&
    s.owner === owner &&
    revision(s.revision) &&
    Object.prototype.hasOwnProperty.call(businessStates, s.mode) &&
    validSchedule(s.schedule) &&
    Number.isInteger(s.onlineAds) &&
    s.onlineAds >= 0 &&
    decimal(s.inventoryUSDT) &&
    typeof s.processing === 'boolean' &&
    Number.isSafeInteger(s.serverTime) &&
    [s.dueMs, s.windowEndsMs, s.nextOpensMs].every((t) => t === null || Number.isSafeInteger(t)) &&
    Array.isArray(s.items) &&
    s.items.every(
      (e) =>
        revision(e.revision) &&
        revision(e.previous) &&
        Object.prototype.hasOwnProperty.call(businessActions, e.action) &&
        Number.isSafeInteger(e.atMs) &&
        validSchedule(e.schedule) &&
        decimal(e.releasedUSDT) &&
        Number.isInteger(e.pausedAds) &&
        e.pausedAds >= 0
    )
  )
}
export function businessTime(ms, zone, offset) {
  if (!Number.isSafeInteger(ms)) return '—'
  if (Number.isInteger(offset) && Math.abs(offset) <= 14 * 60) {
    const clock = new Date(ms + offset * 60000).toISOString().slice(0, 16).replace('T', ' ')
    const name = zone || 'Asia/Shanghai'
    const utc = 'UTC' + (offset < 0 ? '-' : '+') + minuteText(Math.abs(offset))
    return clock + ' ' + name + (['Asia/Shanghai', 'UTC'].includes(name) ? '' : ' (' + utc + ')')
  }
  try {
    return (
      new Intl.DateTimeFormat('zh-CN', {
        timeZone: zone || 'Asia/Shanghai',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        hour12: false
      }).format(new Date(ms)) +
      ' ' +
      (zone || 'Asia/Shanghai')
    )
  } catch {
    return new Date(ms).toISOString().slice(0, 16).replace('T', ' ') + ' UTC'
  }
}
