import moment from 'moment-timezone'
import locations from '../data/chartZoneLocations.js'

const minute = 60000
const dayMs = 86400000
const beijing = 'Asia/Shanghai'
export const commonChartZones = [
  beijing, 'UTC', 'America/New_York', 'Europe/London', 'Asia/Tokyo', 'Asia/Hong_Kong',
  'Asia/Singapore', 'Europe/Paris', 'America/Chicago', 'America/Los_Angeles', 'Europe/Berlin',
  'Europe/Zurich', 'Asia/Dubai', 'Asia/Kolkata', 'Asia/Kathmandu', 'Asia/Seoul', 'Asia/Taipei',
  'Asia/Bangkok', 'Australia/Sydney', 'Pacific/Auckland', 'America/Toronto', 'America/Sao_Paulo',
  'Europe/Istanbul', 'Africa/Johannesburg', 'Africa/Cairo'
]
export const chartZones = [...new Set([...commonChartZones, ...Object.keys(locations)])]
const identifiers = new Set(chartZones)
export const explicitChartZone = z => identifiers.has(z) ? z : undefined
export const preferredChartZone = preferences => explicitChartZone(preferences?.zone) || beijing
export const zoneName = (z = beijing) => z === beijing ? '北京时间' : z === 'UTC' ? 'UTC' : locations[z]?.[0] || '—'

const normalize = s => s.toLowerCase().replace(/[\s_-]/g, '')
const searchNames = new Map()
export function searchChartZones(query, at) {
  const raw = String(query ?? '').trim().normalize('NFKC').replace(/−/g, '-')
  if (!raw) return chartZones
  const offset = /^(?:utc|gmt)?\s*([+-])\s*(\d{1,2})(?::?([0-5]\d))?$|^(?:utc|gmt)$/i.exec(raw)
  if (offset) {
    const minutes = (Number(offset[2] || 0) * 60 + Number(offset[3] || 0)) * (offset[1] === '-' ? -1 : 1)
    return chartZones.filter(z => offsetMinutes(at, z) === minutes)
  }
  if (/^(?:(?:utc|gmt)\s*)?[+-]/i.test(raw)) return []
  const needle = normalize(raw)
  return chartZones.filter(z => {
    if (!searchNames.has(z)) searchNames.set(z, normalize([z, zoneName(z), ...(locations[z] || [])].join('│')))
    return searchNames.get(z).includes(needle)
  })
}

export const chartZoneParam = zone => (explicitChartZone(zone) || beijing).replace(beijing, 'Beijing').replace(/\//g, '~')
export function chartZoneFromParam(value) {
  if (value === 'Beijing') return beijing
  if (typeof value !== 'string' || value.length > 120) return undefined
  return explicitChartZone(value.replace(/%2f|~/gi, '/'))
}

function offsetMinutes(time, zone) {
  if (zone === 'UTC') return 0
  if (zone === beijing && time >= Date.UTC(1992, 0, 1)) return 480
  const rules = moment.tz.zone(zone)
  return rules ? -rules.utcOffset(time) : NaN
}
export function zoneOffsetLabel(time, zone = beijing) {
  if (!Number.isFinite(time)) return '—'
  const total = Math.round(offsetMinutes(time, zone))
  if (!Number.isFinite(total)) return '—'
  if (!total) return 'UTC'
  const n = Math.abs(total), rem = n % 60
  return 'UTC' + (total < 0 ? '-' : '+') + Math.floor(n / 60) + (rem ? ':' + String(rem).padStart(2, '0') : '')
}
const pad = n => String(n).padStart(2, '0')
const localWall = (time, zone) => time + Math.round(offsetMinutes(time, zone) * minute)
export function chartDate(time, zone = beijing, pattern = 'YYYY-MM-DD HH:mm') {
  if (!Number.isFinite(time)) return '—'
  const d = new Date(localWall(time, zone))
  if (!Number.isFinite(d.getTime())) return '—'
  const values = {
    YYYY: d.getUTCFullYear(), MM: pad(d.getUTCMonth() + 1), DD: pad(d.getUTCDate()),
    HH: pad(d.getUTCHours()), mm: pad(d.getUTCMinutes()), ss: pad(d.getUTCSeconds()),
    SSS: String(d.getUTCMilliseconds()).padStart(3, '0')
  }
  return pattern.replace(/YYYY|MM|DD|HH|mm|ss|SSS/g, k => values[k])
}

function wallTime(day, clock) {
  if (typeof day !== 'string' || !/^\d{4}-\d\d-\d\d$/.test(day) ||
      typeof clock !== 'string' || !/^([01]\d|2[0-3]):[0-5]\d(?::[0-5]\d)?$/.test(clock)) return NaN
  const ms = Date.parse(day + 'T' + clock + (clock.length === 5 ? ':00Z' : 'Z'))
  return Number.isFinite(ms) && new Date(ms).toISOString().startsWith(day + 'T') ? ms : NaN
}
const possibleOffsets = new Map()
function candidates(wall, zone) {
  if (!Number.isFinite(wall)) return []
  if (zone === 'UTC') return [wall]
  if (zone === beijing && wall >= Date.UTC(1992, 0, 2)) return [wall - 480 * minute]
  const rules = moment.tz.zone(zone)
  if (!rules) return []
  if (!possibleOffsets.has(zone)) possibleOffsets.set(zone, [...new Set(rules.offsets)])
  return possibleOffsets.get(zone).map(west => wall + Math.round(west * minute))
    .filter(instant => localWall(instant, zone) === wall).sort((a, b) => a - b)
}
export const clockInstants = (day, zone, time = '00:00') => candidates(wallTime(day, time), zone)
export const validWallClock = (day, time) => Number.isFinite(wallTime(day, time))
export function dateInput(day, zone, time = '00:00', fold = 'earlier') {
  const times = clockInstants(day, zone, time)
  return times[fold === 'later' ? times.length - 1 : 0] ?? NaN
}
function occurrence(instant, zone) {
  if (!Number.isFinite(instant) || zone === 'UTC' || (zone === beijing && instant >= Date.UTC(1992, 0, 1))) return null
  const rules = moment.tz.zone(zone)
  if (!rules) return null
  const { untils, offsets } = rules
  let lo = 0, hi = untils.length - 1
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2)
    if (instant < untils[mid]) hi = mid
    else lo = mid + 1
  }
  // A backward transition repeats the same wall clocks on both sides of its UTC instant.
  if (lo > 0 && instant < untils[lo - 1] + (offsets[lo] - offsets[lo - 1]) * minute) return 'later'
  if (lo + 1 < untils.length && instant >= untils[lo] - (offsets[lo + 1] - offsets[lo]) * minute) return 'earlier'
  return null
}
export const clockFold = (instant, zone) => occurrence(instant, zone) || 'earlier'
export const repeatedClock = (instant, zone) => occurrence(instant, zone) !== null
export function chartClockLabel(instant, zone = beijing, pattern = 'YYYY-MM-DD HH:mm', compact = false) {
  const label = chartDate(instant, zone, pattern)
  const fold = pattern.includes('HH') && occurrence(instant, zone)
  if (!fold) return label
  return label + (compact ? (fold === 'earlier' ? '①' : '②') : ' ' + zoneOffsetLabel(instant, zone))
}
export function shiftDay(day, count) {
  const ms = wallTime(day, '00:00') + count * dayMs
  return Number.isFinite(new Date(ms).getTime()) ? new Date(ms).toISOString().slice(0, 10) : ''
}
// A civil day starts at its first actual instant. Some zones skip midnight or an entire date.
function boundary(wall, zone) {
  const times = candidates(wall, zone)
  if (times.length) return times[0]
  const rules = moment.tz.zone(zone)
  if (!rules || !Number.isFinite(wall)) return NaN
  const transition = rules.untils.find((t, i) =>
    Number.isFinite(t) && wall >= t - rules.offsets[i] * minute && wall < t - rules.offsets[i + 1] * minute)
  return transition ?? NaN
}
export const dayBoundary = (day, zone) => boundary(wallTime(day, '00:00'), zone)
export function civilDayStart(day, zone) {
  const start = dayBoundary(day, zone)
  return chartDate(start, zone, 'YYYY-MM-DD') === day ? start : NaN
}
export function civilDaysBetween(from, to) {
  return (wallTime(to, '00:00') - wallTime(from, '00:00')) / dayMs
}
export function shiftCalendarMonths(time, months, zone) {
  if (!Number.isSafeInteger(time) || !Number.isSafeInteger(months)) return NaN
  const d = new Date(localWall(time, zone)), day = d.getUTCDate()
  d.setUTCDate(1)
  d.setUTCMonth(d.getUTCMonth() + months)
  const last = new Date(d.getTime())
  last.setUTCMonth(last.getUTCMonth() + 1, 0)
  d.setUTCDate(Math.min(day, last.getUTCDate()))
  const times = candidates(d.getTime(), zone)
  if (times.length) return times[clockFold(time, zone) === 'later' ? times.length - 1 : 0]
  return boundary(d.getTime(), zone)
}
