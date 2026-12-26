import Decimal from 'decimal.js'
import { chartDate, chartClockLabel, dateInput, civilDayStart, dayBoundary, shiftDay, civilDaysBetween, shiftCalendarMonths,
  validWallClock, repeatedClock, zoneOffsetLabel } from './chartTime.js'
export { chartDate, chartClockLabel, dateInput, shiftCalendarMonths, zoneName, zoneOffsetLabel, explicitChartZone, preferredChartZone,
  chartZoneParam, chartZoneFromParam } from './chartTime.js'
import { readTradeActivity } from './tradeActivity.js'
// The exchange defines candle boundaries in UTC. The display timezone only formats timestamps.
export const DAY = 86400000
export const HISTORY_PAGE_SIZE = 320
export const MAX_WINDOW_BARS = 8192
export const periods = [
  ['1s', '1秒', 1000],
  ['1m', '1分', 60000],
  ['3m', '3分', 180000],
  ['5m', '5分', 300000],
  ['15m', '15分', 900000],
  ['30m', '30分', 1800000],
  ['1h', '1时', 3600000],
  ['2h', '2时', 7200000],
  ['4h', '4时', 14400000],
  ['6h', '6时', 21600000],
  ['8h', '8时', 28800000],
  ['12h', '12时', 43200000],
  ['1d', '1日', DAY],
  ['3d', '3日', 3 * DAY],
  ['1w', '1周', 7 * DAY],
  ['1M', '1月', 30 * DAY]
]
export const periodName = Object.fromEntries(periods.map(([id, name]) => [id, name]))
export const duration = Object.fromEntries(periods.map(([id, , ms]) => [id, ms]))
export const recentPresets = [
  ['1min', '近1分钟'],
  ['1h', '近1小时'],
  ['4h', '近4小时'],
  ['12h', '近12小时'],
  ['1d', '近1日'],
  ['7d', '近7日'],
  ['1M', '近1月'],
  ['3M', '近3月'],
  ['6M', '近6月'],
  ['1y', '近1年'],
  ['all', '全部']
]
export const calendarPresets = [
  ['today', '今天'],
  ['yesterday', '昨天'],
  ['WTD', '本周'],
  ['prevW', '上周'],
  ['currentThird', '本旬'],
  ['prevThird', '上一旬'],
  ['MTD', '本月'],
  ['prevM', '上月'],
  ['QTD', '本季'],
  ['prevQ', '上季'],
  ['HTD', '本半年度'],
  ['prevH', '上一半年度'],
  ['YTD', '今年'],
  ['prevY', '去年']
]
export const presets = [...recentPresets, ...calendarPresets]
const calendarSteps = {
  today: 'day', yesterday: 'day', WTD: 'week', prevW: 'week', currentThird: 'monthThird', prevThird: 'monthThird',
  MTD: 'month', prevM: 'month',
  QTD: 'quarter', prevQ: 'quarter', HTD: 'halfYear', prevH: 'halfYear', YTD: 'year', prevY: 'year'
}
export const rangeStepLabels = {
  day: ['上一天', '下一天'], week: ['上一周', '下一周'], monthThird: ['上一旬', '下一旬'], month: ['上个月', '下个月'],
  quarter: ['上一季', '下一季'], halfYear: ['上一半年度', '下一半年度'], year: ['上一年', '下一年'],
  span: ['上一段', '下一段'], bars: ['前一组', '后一组'],
  session: ['前一天', '后一天']
}
const rollingDuration = {
  '1min': 60000,
  '1h': 3600000,
  '4h': 14400000,
  '12h': 43200000,
  '1d': DAY,
  '7d': 7 * DAY
}
export const lookbackUnits = [
  ['second', '秒', 1000], ['minute', '分钟', 60000], ['hour', '小时', 3600000],
  ['day', '天', DAY], ['week', '周', 7 * DAY]
]
export const zoomAnchors = [
  ['left', '左端'],
  ['center', '中心'],
  ['right', '右端'],
  ['candle', '选中 K 线'],
  ['ratio', '自定比例']
]
export function parseChartPercent(raw) {
  const percent = Number(raw)
  return /^\d{1,3}$/.test(String(raw)) && percent <= 100 ? percent : NaN
}
export function timeZoomFactor(percent, zoomIn) {
  const step = parseChartPercent(percent)
  if (!(step >= 1)) return null
  const factor = 1 + step / 100
  return zoomIn ? factor : 1 / factor
}
export const chartTypes = [
  ['candle_solid', '实心蜡烛'],
  ['candle_stroke', '空心蜡烛'],
  ['ohlc', '美国线'],
  ['line', '收盘折线'],
  ['area', '面积线']
]
export const priceModes = [
  ['normal', '线性'],
  ['percentage', '百分比'],
  ['log', '对数']
]
export const mainStudies = [
  ['MA', '均线 MA'],
  ['EMA', '指数均线 EMA'],
  ['BOLL', '布林带 BOLL'],
  ['BBI', '多空指标 BBI'],
  ['NONE', '无主图指标']
]
export const subStudies = [
  ['MACD', 'MACD'],
  ['RSI', 'RSI'],
  ['KDJ', 'KDJ'],
  ['WR', '威廉指标 WR'],
  ['DMI', '动向指标 DMI'],
  ['OBV', '能量潮 OBV'],
  ['NONE', '无副图指标']
]
export const rangeRuler = 'exchangeRangeRuler'
export const drawingTools = [
  [rangeRuler, '区间量尺', 2],
  ['segment', '趋势线', 2],
  ['horizontalStraightLine', '水平线', 1],
  ['priceChannelLine', '价格通道', 3],
  ['fibonacciLine', '斐波那契回撤', 2],
  ['rayLine', '射线', 2],
  ['straightLine', '延长线', 2],
  ['verticalStraightLine', '垂直线', 1],
  ['horizontalRayLine', '水平射线', 2],
  ['parallelStraightLine', '平行线', 3]
]
export const chartPreferenceKey = 'exchange.chart.preferences.v1'
const pad = n => String(n).padStart(2, '0')
// Read decimal digits before conversion so sub-millisecond values stay in their original candle.
export function marketTimestamp(raw) {
  if (typeof raw !== 'string' || raw.length > 48) return NaN
  const value = raw.trim()
  const seconds = /^(\d{10})(?:\.(\d{1,9}))?$/.exec(value)
  if (seconds) return Number(seconds[1]) * 1000 + Number((seconds[2] || '').padEnd(3, '0').slice(0, 3))
  if (/^\d{13}(?:\d{3}){0,2}$/.test(value)) return Number(value.slice(0, 13))
  const iso = /^(\d{4}-\d\d-\d\d)[Tt](\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?([Zz]|([+-])([01]\d|2[0-3]):([0-5]\d))$/.exec(value)
  if (!iso) return NaN
  const [, day, clock, fraction = '', , sign, hours = '0', minutes = '0'] = iso
  const utc = dateInput(day, 'UTC', clock)
  const offsetMinutes = (Number(hours) * 60 + Number(minutes)) * (sign === '-' ? -1 : 1)
  return utc - offsetMinutes * 60000 + Number(fraction.padEnd(3, '0').slice(0, 3))
}
export const clockColumns = ['时', '分', '秒'].map((unit, i) =>
  Array.from({ length: i === 0 ? 24 : 60 }, (_, n) => pad(n) + ' ' + unit)
)
export function clockIndices(time) {
  if (typeof time !== 'string' || !Number.isFinite(dateInput('2000-01-01', 'UTC', time))) return [0, 0, 0]
  const [hours, minutes, seconds = '00'] = time.split(':')
  return [Number(hours), Number(minutes), Number(seconds)]
}
export function clockSelection(indices) {
  if (!Array.isArray(indices) || indices.length !== 3) return null
  const parts = clockColumns.map((column, i) => {
    const v = indices[i]
    if ((typeof v !== 'number' && typeof v !== 'string') || !/^[0-9]{1,2}$/.test(String(v))) return null
    return Number(v) < column.length ? pad(Number(v)) : null
  })
  return parts.includes(null) ? null : parts.join(':')
}
export function rangePeriod(start, end, allowSeconds = true) {
  const span = end - start + 1
  return (periods.find(([id, , ms]) => (allowSeconds || id !== '1s') && span / ms <= 135) ||
    periods[periods.length - 1])[0]
}
// Use exchange bucket boundaries, including the partial candles at both ends of a civil date range.
export function rangeSlotCount(start, end, frame) {
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start > end ||
    !Object.prototype.hasOwnProperty.call(duration, frame)) return 0
  if (frame === '1M') {
    const a = new Date(start), b = new Date(end)
    return (b.getUTCFullYear() - a.getUTCFullYear()) * 12 + b.getUTCMonth() - a.getUTCMonth() + 1
  }
  return (bucketStart(end, frame) - bucketStart(start, frame)) / duration[frame] + 1
}
export function fixedRange(view, frame) {
  const count = rangeSlotCount(view.start, view.end, frame)
  if (!count) throw Error('日期或 K 线周期无效')
  if (count > MAX_WINDOW_BARS)
    throw Error('所选区间包含 ' + count + ' 个周期，单次最多 ' + MAX_WINDOW_BARS + ' 个。请缩小日期范围或选择更长的 K 线周期。')
  return { ...view, frame, fixedFrame: true }
}
function buildBarWindow(time, frame, count, placement, zone, now, origin=time, page=0) {
  const before = Math.round((count - 1) * placement / 100)
  const first = shiftBucket(bucketStart(time, frame), frame, -before)
  const start = Math.max(dateInput('2009-01-01', zone), first)
  const end = Math.min(now, shiftBucket(first, frame, count) - 1)
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start > end) return null
  const range = {kind:'range', start, end, frame, fixedFrame:true, timed:true, step:{unit:'bars', time, origin, page, count, placement}}
  return {...range, label:rangeDateLabel(range, zone)}
}
export function barWindow(time, frame, rawCount, placement, zone, now) {
  if (!Number.isSafeInteger(time) || time < dateInput('2009-01-01',zone) || time > now)
    throw Error('请选择 2009-01-01 至当前时间内的有效时刻')
  if (!Object.prototype.hasOwnProperty.call(duration, frame)) throw Error('请选择有效的 K 线周期')
  const count = Number(rawCount)
  if (!/^\d{1,4}$/.test(String(rawCount)) || !Number.isInteger(count) || count < 1 || count > MAX_WINDOW_BARS)
    throw Error('窗口长度须为 1 至 '+MAX_WINDOW_BARS+' 个周期')
  if (!Number.isInteger(placement) || placement < 0 || placement > 100) throw Error('锚点位置须为 0 至 100 的整数百分比')
  return buildBarWindow(time, frame, count, placement, zone, now)
}
const calendarMonths = { month: 1, quarter: 3, halfYear: 6, year: 12 }
export const historicalPeriods = { day: '日', week: '周', monthThird: '旬', month: '月', quarter: '季', halfYear: '半年', year: '年' }

function periodStartDay(day, unit, shift, days) {
  if (unit === 'day') return shiftDay(day, shift * days)
  const local = new Date(day + 'T00:00:00Z')
  if (unit === 'week') return shiftDay(day, 7 * shift - (local.getUTCDay() + 6) % 7)
  let month = local.getUTCMonth(), date = 1
  if (unit === 'monthThird') {
    const third = Math.min(2, Math.floor((local.getUTCDate() - 1) / 10)) + shift
    const monthShift = Math.floor(third / 3)
    month += monthShift
    date += (third - monthShift * 3) * 10
  } else {
    const months = calendarMonths[unit]
    month += shift * months - month % months
  }
  return new Date(Date.UTC(local.getUTCFullYear(), month, date)).toISOString().slice(0, 10)
}

// Keep the nominal boundary even when its first date was deleted. This keeps a
// multi-day window on the same calendar grid when the customer pages back.
function calendarBounds(day, unit, zone, shift, days = 1) {
  let page = shift
  while (true) {
    const first = periodStartDay(day, unit, page, days)
    const begin = dayBoundary(first, zone)
    const until = dayBoundary(periodStartDay(day, unit, page + 1, days), zone)
    if (!shift || begin !== until || !Number.isFinite(begin)) return { day: first, begin, until }
    page += Math.sign(shift)
  }
}

export function calendarRange(day, unit, zone, now, allowSeconds = true, shift = 0) {
  const midnight = civilDayStart(day, zone)
  const earliest = dateInput('2009-01-01', zone)
  if (!Number.isFinite(midnight) && validWallClock(day, '00:00'))
    throw new Error('所选时区跳过了 ' + day + '，请选择相邻日期')
  if (!Number.isSafeInteger(midnight) || midnight < earliest || midnight > now)
    throw new Error('请选择 2009-01-01 至今天的日期')
  if (!Object.prototype.hasOwnProperty.call(historicalPeriods, unit)) throw new Error('请选择日历周期')
  const bounds = calendarBounds(day, unit, zone, shift)
  const start = Math.max(bounds.begin, earliest)
  const end = Math.min(bounds.until - 1, now)
  if (start > end) throw new Error('该日历区间超出可查看的日期')
  const step = { unit, day: bounds.day }
  const range = { kind: 'range', start, end, step, frame: rangePeriod(start, end, allowSeconds) }
  return { ...range, label: rangeDateLabel(range, zone) }
}

export function presetRange(id, now, zone, allowSeconds = true) {
  const day = chartDate(now, zone, 'YYYY-MM-DD')
  const label = presets.find(([key]) => key === id)[1]
  const unit = calendarSteps[id]
  if (unit) {
    const shift = id === 'yesterday' || id.startsWith('prev') ? -1 : 0
    return { ...calendarRange(day, unit, zone, now, allowSeconds, shift), label }
  }
  const today = civilDayStart(day, zone)
  const start = id === 'all' ? civilDayStart('2009-01-01', zone) : rollingDuration[id]
    ? now - rollingDuration[id] + 1
    : shiftCalendarMonths(today, -{ '1M': 1, '3M': 3, '6M': 6, '1y': 12 }[id], zone)
  const end = now
  return {
    kind: 'range', start, end, label,
    step: id === 'all' ? null : { unit: 'span', anchor: start, span: end - start + 1 },
    frame: rangePeriod(start, end, allowSeconds)
  }
}
export function customRange({ fromDay, toDay, fromClock, toClock, fromFold, toFold, zone, now, allowSeconds = true }) {
  const timed = fromClock !== undefined || toClock !== undefined
  const start = timed ? dateInput(fromDay, zone, fromClock || '', fromFold) : civilDayStart(fromDay, zone)
  const endTime = timed ? dateInput(toDay, zone, toClock || '', toFold) : civilDayStart(toDay, zone)
  if (!timed) {
    const missing = !Number.isFinite(start) ? fromDay : !Number.isFinite(endTime) ? toDay : null
    if (missing && validWallClock(missing, '00:00')) throw Error('所选时区跳过了 ' + missing + '，请选择相邻日期')
  }
  if (!Number.isFinite(start) || !Number.isFinite(endTime))
    throw new Error(timed ? '请输入有效日期和时间，例如 14:30:05' : '请输入有效日期，例如 2024-02-29')
  if (start < dateInput('2009-01-01', zone) || start > now || endTime > now)
    throw new Error('日期时间须在 2009-01-01 和当前时间之间')
  const until = timed ? endTime + (toClock.length === 5 ? 60000 : 1000) : dayBoundary(shiftDay(toDay, 1), zone)
  const end = Math.min(now, until - 1)
  if (start > end) throw new Error(timed ? '开始时间须早于或等于结束时间' : '开始日期须早于或等于结束日期')
  const step = { unit: 'span', anchor: start, span: until - start,
    ...(!timed ? { days: civilDaysBetween(fromDay, toDay) + 1, day: fromDay, zone } : {}) }
  const range = { kind: 'range', start, end, frame: rangePeriod(start, end, allowSeconds), timed, step }
  return { ...range, label: rangeDateLabel(range, zone) }
}

export function lookbackRange(rawCount, unit, anchor, zone, now, allowSeconds = true, forward = false) {
  const scale = lookbackUnits.find(([key]) => key === unit)
  const count = Number(rawCount)
  if (!scale || !/^\d{1,10}$/.test(String(rawCount)) || !Number.isSafeInteger(count) || count < 1)
    throw Error('请输入正整数时长，并选择时间单位')
  if (!Number.isSafeInteger(anchor) || anchor > now)
    throw Error('请选择当前时间以前的有效时刻')
  const span = count * scale[2]
  const start = forward ? anchor : anchor - span
  const until = forward ? anchor + span : anchor
  if (!Number.isSafeInteger(span) || start < dateInput('2009-01-01', zone))
    throw Error('回看起点须在 2009-01-01 及以后')
  if (!Number.isSafeInteger(until) || until > now) throw Error('区间结束时刻超出当前时间，请缩短时长或提前起点')
  const end = until - 1
  const range = { kind: 'range', start, end, timed: true, frame: rangePeriod(start, end, allowSeconds),
    step: { unit: 'span', anchor: start, span, lookback: { count, unit, ...(forward ? {forward:true} : {}) } } }
  return { ...range, label: rangeDateLabel(range, zone) }
}

export function sessionEndDay(day, fromClock, toClock, zone, fromFold = 'earlier', toFold = 'earlier') {
  if (!validWallClock(day, fromClock) || !validWallClock(day, toClock)) return day
  const start = dateInput(day, zone, fromClock, fromFold)
  const end = dateInput(day, zone, toClock, toFold)
  const seconds = value => value.length === 5 ? value + ':00' : value
  const sameDay = Number.isFinite(start) && Number.isFinite(end) ? end > start : seconds(toClock) > seconds(fromClock)
  return sameDay ? day : chartDate(dayBoundary(shiftDay(day, 1), zone), zone, 'YYYY-MM-DD')
}
// On a rollback day one choice can end later today while the other ends tomorrow.
// Resolving both against the schedule also handles a fold at the end of an overnight session.
export function sessionEndChoices(day, from, to, zone, fromFold) {
  const result = []
  for (const fold of ['earlier', 'later']) {
    const endDay = sessionEndDay(day, from, to, zone, fromFold, fold)
    const at = dateInput(endDay, zone, to, fold)
    if (Number.isFinite(at) && !result.some(choice => choice.at === at))
      result.push({ fold, at, day: endDay })
  }
  return result.sort((a, b) => a.at - b.at)
}
export function dailySessionRange(day, fromClock, toClock, zone, now, allowSeconds = true, fromFold = 'earlier', toFold = 'earlier') {
  const start = dateInput(day, zone, fromClock, fromFold)
  const endDay = sessionEndDay(day, fromClock, toClock, zone, fromFold, toFold)
  const until = dateInput(endDay, zone, toClock, toFold)
  if (!Number.isFinite(start) || !Number.isFinite(until)) throw Error('请填写该时区实际存在的起止日期和时间')
  if (start < dateInput('2009-01-01', zone) || start > now) throw Error('时段开始须在 2009-01-01 和当前时间之间')
  const range = { kind: 'range', start, end: Math.min(now, until - 1), timed: true, frame: rangePeriod(start, until - 1, allowSeconds),
    step: { unit: 'session', anchor: start, span: until - start, day, fromClock, toClock, zone, fromFold, toFold } }
  return { ...range, label: rangeDateLabel(range, zone) }
}
export function rangeDateLabel({ start, end, timed, step }, zone) {
  const from = chartDate(start, zone, 'YYYY-MM-DD')
  const to = chartDate(end, zone, 'YYYY-MM-DD')
  const whole = start === civilDayStart(from, zone) && end === dayBoundary(shiftDay(to, 1), zone) - 1
  if (from === to && whole) return from
  const includeOffset = zoneOffsetLabel(start, zone) !== zoneOffsetLabel(end, zone) || repeatedClock(start, zone) || repeatedClock(end, zone)
  const clock = t => chartDate(t, zone, 'HH:mm:ss') + (includeOffset ? ' ' + zoneOffsetLabel(t, zone) : '')
  if (from === to) return from + ' ' + clock(start) + '–' + clock(end)
  const lastDay = from.slice(0, 4) === to.slice(0, 4) ? to.slice(5) : to
  return timed || (step?.unit === 'span' && !whole)
    ? from + ' ' + clock(start) + ' 至 ' + lastDay + ' ' + clock(end)
    : from + ' 至 ' + lastDay
}

export function adjacentRange(view, direction, zone, now, allowSeconds = true) {
  if (view?.kind !== 'range' || !view.step || ![-1, 1].includes(direction)) return null
  const { unit } = view.step
  if (unit === 'bars') {
    const { count, placement, origin } = view.step
    const frame = !allowSeconds && view.frame === '1s' ? '1m' : view.frame
    const page = view.step.page + direction, n = count * page
    const next = frame === '1M' ? shiftCalendarMonths(origin, n, 'UTC') : origin + duration[frame] * n
    return buildBarWindow(next, frame, count, placement, zone, now,origin,page)
  }
  let begin, until, step
  if (unit === 'session') {
    const rule = view.step
    const scheduleZone = rule.zone || zone
    let day = rule.day || chartDate(rule.anchor, scheduleZone, 'YYYY-MM-DD')
    const from = rule.fromClock || chartDate(rule.anchor, scheduleZone, 'HH:mm:ss')
    const to = rule.toClock || chartDate(rule.anchor + rule.span, scheduleZone, 'HH:mm:ss')
    // A recurring local time can be skipped on a clock change or a deleted civil day.
    for (let attempt = 0; attempt < 3; attempt++) {
      day = shiftDay(day, direction)
      begin = dateInput(day, scheduleZone, from, rule.fromFold)
      until = dateInput(sessionEndDay(day, from, to, scheduleZone, rule.fromFold, rule.toFold), scheduleZone, to, rule.toFold)
      if (Number.isFinite(begin) && Number.isFinite(until)) break
    }
    step = { ...rule, day, zone: scheduleZone, fromClock: from, toClock: to, anchor: begin, span: until - begin }
  } else if (unit === 'span') {
    const rule = view.step
    if (rule.days) {
      const bounds = calendarBounds(rule.day, 'day', rule.zone, direction, rule.days)
      begin = bounds.begin
      until = bounds.until
      step = { ...rule, day: bounds.day, anchor: begin, span: until - begin }
    } else {
      begin = rule.anchor + direction * rule.span
      until = begin + rule.span
      step = { ...rule, anchor: begin }
    }
  } else {
    // Rebuild civil boundaries in the selected zone, including when the display zone changed.
    const bounds = calendarBounds(view.step.day, unit, zone, direction)
    begin = bounds.begin
    until = bounds.until
    step = { unit, day: bounds.day }
  }
  const earliest = dateInput('2009-01-01', zone)
  if(unit==='session' && begin<earliest)return null
  const start = Math.max(earliest, begin)
  const end = Math.min(until - 1, now)
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start > end) return null
  const range = { ...view, start, end, step, frame: rangePeriod(start, unit==='session'?until-1:end, allowSeconds) }
  if (view.fixedFrame) {
    range.frame = !allowSeconds && view.frame === '1s' ? '1m' : view.frame
    if (rangeSlotCount(start, end, range.frame) > MAX_WINDOW_BARS) return null
  } else if (view.savedWindow) {
    range.frame = !allowSeconds && view.frame === '1s' ? '1m' : view.frame
    delete range.firstFraction
    delete range.barCapacity
  }
  return { ...range, label: rangeDateLabel(range, zone) }
}
export function bucketStart(ts, frame) {
  if (frame === '1M') {
    const d = new Date(ts)
    return Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), 1)
  }
  const origin = frame === '1w' ? 4 * DAY : 0
  return Math.floor((ts - origin) / duration[frame]) * duration[frame] + origin
}
export function shiftBucket(open, frame, count) {
  if (frame !== '1M') return open + duration[frame] * count
  const d = new Date(open)
  return Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + count, 1)
}
export const nextBucket = (open, frame) => shiftBucket(open, frame, 1)
export function firstVisibleBar(rows, view, frame) {
  if (view.kind === 'latest') return rows.length ? 0 : -1
  const from = view.kind === 'point' ? view.time : view.start
  const to = view.kind === 'point' ? view.time : view.end
  return rows.findIndex((r) => r[0] <= to && nextBucket(r[0], frame) > from)
}
export function timeForFrameChange(selection, visible, focused, frame) {
  if (selection.kind === 'latest' && (!visible.count || visible.atLatest)) return null
  const onScreen = (ts) => visible.count && ts >= visible.from && ts < nextBucket(visible.to, frame)
  const focus = Number.isFinite(focused) && onScreen(focused) ? focused : null
  if (selection.kind === 'point' && (!visible.count || onScreen(selection.time))) {
    if (!focus || (selection.time >= focus && selection.time < nextBucket(focus, frame)))
      return selection.time
  }
  if (focus || visible.center) return focus || visible.center
  if (selection.kind === 'range') return selection.start + Math.floor((selection.end - selection.start) / 2)
  return null
}
export function viewForSourceChange(selection, visible, focused, frame, zone) {
  if (selection.kind === 'range') return selection
  const time = selection.kind === 'latest' && visible.atLatest === false
    ? timeForFrameChange(selection, visible, focused, frame) : null
  const view = time == null ? selection : { kind: 'point', time, label: chartClockLabel(time, zone, 'YYYY-MM-DD HH:mm:ss') }
  const capacity = visible.barCapacity
  return visible.count && Number.isSafeInteger(capacity) && capacity > 0 ? { ...view, barCapacity: capacity } : view
}
export function candleForReadout(rows, focused, visible, selection, frame, recent = []) {
  const picked = visible.inspection?.row ?? focused
  if (selection.kind === 'latest' && recent.length) {
    if (!picked && visible.atLatest) return recent[recent.length - 1]
    const previous = picked || visible.last || rows[rows.length - 1]
    if (previous) return recent.find((row) => row[0] === previous[0]) || previous
  }
  if (picked) return picked
  if (
    selection.kind === 'point' &&
    (!visible.count || (selection.time >= visible.from && selection.time < nextBucket(visible.to, frame)))
  ) {
    const point = firstVisibleBar(rows, selection, frame)
    if (point >= 0) return rows[point]
  }
  return visible.last || rows[rows.length - 1]
}
export function normalizeBars(raw, activityByTime) {
  const byTime = new Map()
  for (const row of raw || []) {
    if (!Array.isArray(row) || row.length < 6 || row.slice(0, 6).some((v) => v == null || v === '')) continue
    const r = row.slice(0, 6).map(Number)
    if (
      r.every(Number.isFinite) &&
      Number.isSafeInteger(r[0]) &&
      r[0] > 0 &&
      r[3] > 0 &&
      r[5] >= 0 &&
      r[1] >= r[3] &&
      r[4] >= r[3] &&
      r[2] >= Math.max(r[1], r[4])
    ) {
      const activity = readTradeActivity(activityByTime ? activityByTime[r[0]] : row[6], row[5])
      if (activity) r.push(activity)
      byTime.set(r[0], r)
    }
  }
  return Array.from(byTime.values()).sort((a, b) => a[0] - b[0])
}
export function archivedBars(series, frame) {
  if (!series) return []
  if (series[frame]) return normalizeBars(series[frame])
  // Public multi-day opens can use a different phase from the venue's UTC buckets.
  if (frame === '3d') return []
  const available = Object.keys(series)
    .filter(
      (k) =>
        duration[k] < duration[frame] &&
        (frame === '1M' ? DAY % duration[k] === 0 : duration[frame] % duration[k] === 0)
    )
    .sort((a, b) => duration[b] - duration[a])
  for (const source of available) {
    const out = []
    let group,
      expected,
      summedVolume,
      valid = false
    for (const r of normalizeBars(series[source])) {
      const start = bucketStart(r[0], frame)
      if (!group || group[0] !== start) {
        if (group && valid && expected === nextBucket(group[0], frame)) out.push(group)
        // A rollup cannot inherit the first child's activity breakdown.
        group = [start, ...r.slice(1, 6)]
        summedVolume = new Decimal(r[5])
        valid = r[0] === start
      } else {
        valid = valid && r[0] === expected
        group[2] = Math.max(group[2], r[2])
        group[3] = Math.min(group[3], r[3])
        group[4] = r[4]
        summedVolume = summedVolume.plus(r[5])
        group[5] = summedVolume.toNumber()
      }
      expected = nextBucket(r[0], source)
    }
    if (group && valid) out.push(group)
    if (out.length) return out
  }
  return []
}
export function initialQuery(view, frame, now) {
  if (view.kind === 'point') return { endTime: Math.min(now, view.time + duration[frame] * 34) }
  if (view.kind === 'range') {
    const count = rangeSlotCount(view.start, view.end, frame)
    const warmup = view.fixedFrame ? 120 : Math.max(0, Math.min(120, HISTORY_PAGE_SIZE - count - 3))
    const first = bucketStart(view.start, frame)
    return {
      startTime: Math.max(0, shiftBucket(first, frame, -warmup)),
      endTime: view.end
    }
  }
  return {}
}
export function fitsView(rows, view, frame) {
  return firstVisibleBar(rows, view, frame) >= 0
}
export function chartSnapshot(entry, packaged, view, frame, params) {
  // Do not bridge a gap between a packaged release and the device's last live page.
  const crop = (rows) =>
    rows.filter(
      ([t]) =>
        (params.startTime === undefined || t >= params.startTime) &&
        (params.endTime === undefined || t <= params.endTime)
    )
  const stored = crop(normalizeBars(entry?.rows)),
    bundled = crop(packaged)
  const candidates = [stored, bundled].filter((rows) => fitsView(rows, view, frame))
  const lastTime = (rows) => rows[rows.length - 1][0]
  if (view.kind === 'latest') candidates.sort((a, b) => lastTime(b) - lastTime(a))
  const rows = candidates[0]
  if (!rows) return { rows: [], asOf: null, status: '' }
  if (
    rows === stored &&
    lastTime(rows) === entry.rows[entry.rows.length - 1]?.[0] &&
    Number.isSafeInteger(entry.asOf)
  )
    return {
      rows,
      asOf: entry.asOf,
      status: 'snapshot',
      ...(entry.asOfPrecision ? { asOfPrecision: entry.asOfPrecision } : {})
    }
  return { rows, asOf: lastTime(rows), status: 'snapshotOpen' }
}
export { chartPrecision, decimalPlaces, candlePriceDigits } from './pricePrecision.js'

// Return the actual candle at or before a timestamp. Sparse markets can skip whole periods.
export function candleIndexAt(rows, timestamp) {
  let low = 0,
    high = rows.length
  while (low < high) {
    const middle = Math.floor((low + high) / 2)
    if (rows[middle].timestamp <= timestamp) low = middle + 1
    else high = middle
  }
  return low - 1
}

function rulerBarAt(rows, timestamp, frame) {
  const index = candleIndexAt(rows, timestamp)
  return index >= 0 && timestamp < nextBucket(rows[index].timestamp, frame) ? index : -1
}

export function readRuler(overlay, rows, frame, chartDigits) {
  if (overlay?.name !== rangeRuler || overlay.points?.length !== 2) return null
  const [a, b] = overlay.points
  if (![a, b].every(p => p && Number.isSafeInteger(p.timestamp) && Number.isFinite(p.value))) return null
  const originalDigits = overlay.extendData?.digits
  const digits = Number.isInteger(originalDigits) && originalDigits >= 0 && originalDigits <= 16
    ? originalDigits : chartDigits ?? 2
  const start = Number(a.value.toFixed(digits))
  const end = Number(b.value.toFixed(digits))
  const difference = Number((end - start).toFixed(digits))
  const first = rulerBarAt(rows, a.timestamp, frame)
  const last = rulerBarAt(rows, b.timestamp, frame)
  return {
    id: overlay.id,
    startTime: a.timestamp,
    endTime: b.timestamp,
    start,
    end,
    difference,
    digits,
    percent: start > 0 ? difference / start * 100 : null,
    elapsed: Math.abs(b.timestamp - a.timestamp),
    bars: first >= 0 && last >= 0 ? Math.abs(last - first) : null
  }
}

export function elapsedLabel(milliseconds, maxUnit = 'day') {
  let seconds = Math.floor(milliseconds / 1000)
  const values = []
  for (const [size, unit] of [[86400, '天'], [3600, '小时'], [60, '分'], [1, '秒']]) {
    if (unit === '天' && maxUnit === 'hour') continue
    const whole = Math.floor(seconds / size)
    if (whole) values.push(whole + unit)
    seconds %= size
  }
  return values.join(' ') || '0秒'
}

export function rangeCoverageLabel({ start, end }, frame) {
  const ms = end - start + 1
  const count = rangeSlotCount(start, end, frame)
  if (!count) return ''
  const length = elapsedLabel(ms, ms < 2 * DAY ? 'hour' : 'day')
  const slots = String(count).replace(/\B(?=(\d{3})+(?!\d))/g, ',')
  return '实际时长 ' + length + ' · 覆盖 ' + slots + ' 个' + periodName[frame] + '周期'
}
