import Decimal from 'decimal.js'
const D = Decimal.clone({ precision: 60 })
export const markets = { spot: '现货', margin: '逐仓杠杆', futures: '永续合约' }
export const states = {
  running: '执行中',
  paused: '已暂停',
  cancelled: '已取消',
  stopped: '已停止',
  filled: '全部成交',
  partial: '部分成交',
  expired: '未成交'
}
export const actions = {
  create: '创建',
  pause: '暂停',
  resume: '恢复',
  cancel: '结束',
  stop: '系统停止',
  missed: '错过执行',
  blocked: '自动暂停',
  slice: '分时成交'
}
export const symbols = ['BTC', 'ETH', 'BNB', 'SOL']
export const intervals = [10, 30, 60, 300, 900]
export const active = (p) => ['running', 'paused'].includes(p?.state)
export const label = (s) =>
  s.market === 'futures'
    ? s.contract
      ? s.side === 'sell'
        ? '平多'
        : '平空'
      : s.side === 'buy'
        ? '开多'
        : '开空'
    : s.side === 'buy'
      ? '买入'
      : '卖出'
export const duration = (seconds) =>
  seconds >= 3600 && seconds % 3600 === 0
    ? seconds / 3600 + ' 小时'
    : seconds >= 60 && seconds % 60 === 0
      ? seconds / 60 + ' 分钟'
      : seconds + ' 秒'
export const uid = (v) => typeof v === 'string' && /^[a-f0-9]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(v)
const money = (v) => typeof v === 'string' && /^(?:0|[1-9]\d{0,19})(?:\.\d{1,8})?$/.test(v)
const positive = (v) => money(v) && new D(v).gt(0)
const count = (v) => Number.isSafeInteger(v) && v >= 0
const time = (v) => count(v) && v > 0 && v < 253400000000000
const seq = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
export function stepFor(m, s) {
  return m === 'futures' ? '0.0001' : s === 'BTC' ? '0.00001' : s === 'ETH' ? '0.0001' : '0.001'
}
export function portions(s, minSeconds = 20) {
  if (
    !s ||
    !Object.hasOwn(markets, s.market) ||
    !symbols.includes(s.symbol) ||
    !['buy', 'sell'].includes(s.side) ||
    ![1, 2, 3, 5, 10].includes(s.leverage) ||
    (s.market !== 'futures' && s.leverage !== 1) ||
    !(s.contract === null || (uid(s.contract) && s.market === 'futures' && s.leverage === 1)) ||
    typeof s.carry !== 'boolean' ||
    typeof s.autoRepay !== 'boolean' ||
    (s.autoRepay && s.market !== 'margin')
  )
    return null
  if (
    !count(s.parts) ||
    s.parts < 2 ||
    s.parts > 1440 ||
    !intervals.includes(s.interval) ||
    s.interval * s.parts < minSeconds ||
    s.interval * s.parts > 86400 ||
    !count(s.delay) ||
    s.delay > 604800 ||
    (s.delay !== 0 && s.delay < 60)
  )
    return null
  if (!positive(s.quantity) || !positive(s.price)) return null
  const q = new D(s.quantity),
    p = new D(s.price),
    step = stepFor(s.market, s.symbol)
  const units = q.div(step)
  if (!units.isInteger() || p.dp() > 2 || q.gt(1e9) || p.gt(1e9) || q.times(p).gt(1e9)) return null
  const small = units.div(s.parts).floor().times(step)
  if (small.isZero() || (!s.contract && small.times(p).lt(5))) return null
  return {
    minimum: small.toFixed(),
    maximum: units.div(s.parts).ceil().times(step).toFixed(),
    step,
    notional: q.times(p).toDP(8, D.ROUND_DOWN).toFixed()
  }
}
export function limitFromMark(mark, side) {
  if (!positive(mark) || !['buy', 'sell'].includes(side)) return ''
  const bound = new D(mark).toDP(2, side === 'buy' ? D.ROUND_FLOOR : D.ROUND_CEIL)
  return bound.gt(0) ? bound.toFixed() : ''
}
// The matching engine rounds collateral up per leg, and reserves fees up
// per smallest base unit before multiplying by the number of units.
export function initialMargin(s, fees) {
  const stats = portions(s)
  if (
    s.market !== 'futures' ||
    s.contract ||
    !stats ||
    !fees ||
    ![fees.takerPpm, fees.makerPpm].every((v) => count(v) && v <= 1e6)
  )
    return null
  const units = new D(s.quantity).div(stats.step)
  const larger = units.mod(s.parts)
  const margin = (qty) => new D(qty).mul(s.price).div(s.leverage).toDP(8, D.ROUND_CEIL)
  const unitFee = new D(stats.step)
    .mul(s.price)
    .mul(Math.max(fees.makerPpm, fees.takerPpm))
    .div(1e6)
    .toDP(8, D.ROUND_CEIL)
  return margin(stats.minimum)
    .mul(new D(s.parts).sub(larger))
    .add(margin(stats.maximum).mul(larger))
    .add(unitFee.mul(units))
    .toFixed()
}
export function termsOK(t, owner) {
  if (!owner || !uid(t?.id) || t.owner !== owner || !time(t.previewMs) || t.expiresMs !== t.previewMs + 60000)
    return false
  const stats = portions(t.spec)
  if (!stats || !Object.keys(stats).every((k) => t[k] === stats[k])) return false
  const { spec: s, funds: f, fees } = t
  const spend = s.contract || (s.market !== 'futures' && s.side === 'sell') ? s.symbol : 'USDT'
  if (
    !f ||
    f.asset !== spend ||
    !positive(f.required) ||
    !money(f.available) ||
    new D(f.available).lt(f.required) ||
    !(s.market === 'spot' ? f.mark === null : positive(f.mark))
  )
    return false
  if (s.contract && f.required !== s.quantity) return false
  if (s.market === 'futures' && !s.contract && initialMargin(s, fees) !== f.required) return false
  if (s.market !== 'futures' && f.required !== (s.side === 'buy' ? stats.notional : s.quantity)) return false
  return (
    !!fees &&
    typeof fees.revision === 'string' &&
    /^(0|[1-9]\d{0,18})$/.test(fees.revision) &&
    [fees.takerPpm, fees.makerPpm].every((v) => count(v) && v <= 1e6)
  )
}
export function validQuote(q, owner, s) {
  return (
    termsOK(q?.terms, owner) &&
    q.terms.previewMs === q.serverMs &&
    typeof q.stamp === 'string' &&
    /^[a-f0-9]{64}$/.test(q.stamp) &&
    Object.keys(q.terms.spec).every((k) => s[k] === q.terms.spec[k]) &&
    Object.keys(s).every((k) => s[k] === q.terms.spec[k])
  )
}
export function validPlan(p, owner) {
  if (
    !termsOK(p?.terms, owner) ||
    p.owner !== owner ||
    p.terms.id !== p.id ||
    !seq(p.seq) ||
    !Object.hasOwn(states, p.state)
  )
    return false
  const t = p.terms,
    s = t.spec
  return (
    time(p.createdMs) &&
    t.previewMs <= p.createdMs &&
    p.createdMs < t.expiresMs &&
    time(p.updatedMs) &&
    p.createdMs <= p.updatedMs &&
    [p.revision, p.done, p.attempts].every(count) &&
    p.done <= s.parts &&
    p.attempts <= p.done &&
    p.revision >= p.attempts &&
    [p.filled, p.remaining, p.amount, p.missed].every(money) &&
    new D(p.filled).plus(p.remaining).eq(s.quantity) &&
    new D(p.missed).lte(p.remaining) &&
    (p.filled === '0' ? p.average === null : positive(p.average)) &&
    (active(p)
      ? time(p.nextMs) && positive(p.scheduled) && new D(p.scheduled).lte(p.remaining) && p.done < s.parts
      : p.nextMs === 0 && p.scheduled === null) &&
    (p.state === 'filled' ? p.remaining === '0' : p.remaining !== '0') &&
    typeof p.reason === 'string'
  )
}
function pageOK(v, owner) {
  return (
    v?.scope === 'mine' &&
    v.owner === owner &&
    time(v.serverMs) &&
    Array.isArray(v.items) &&
    v.items.length <= 20 &&
    v.items.every((e, i) => seq(e?.seq) && (!i || new D(e.seq).lt(v.items[i - 1].seq))) &&
    (v.next === null || (v.items.length === 20 && v.next === v.items[19].seq))
  )
}
export function validList(v, owner) {
  return pageOK(v, owner) && [20, 300].includes(v.minimumSeconds) && v.items.every((p) => validPlan(p, owner))
}
export function validEvents(v, owner, id) {
  return (
    pageOK(v, owner) &&
    validPlan(v.plan, owner) &&
    v.plan.id === id &&
    v.items.every(
      (e) =>
        Object.hasOwn(actions, e.action) &&
        e.action !== 'create' &&
        time(e.atMs) &&
        time(e.dueMs) &&
        count(e.revision) &&
        e.revision <= v.plan.revision &&
        count(e.first) &&
        e.first >= 1 &&
        count(e.count) &&
        [e.quantity, e.filled, e.amount].every(money) &&
        new D(e.filled).lte(e.quantity) &&
        (e.filled === '0' ? e.average === null : positive(e.average)) &&
        (e.action === 'slice' ? uid(e.order) && e.count === 1 : e.order === null) &&
        typeof e.note === 'string'
    )
  )
}
export const quoteBody = (q) => ({ kind: 'twap', terms: q.terms, stamp: q.stamp })
export function validPending(p, owner) {
  if (
    !owner ||
    p?.owner !== owner ||
    typeof p.key !== 'string' ||
    typeof p.nonce !== 'string' ||
    !/^[-A-Za-z0-9_:.]{12,96}$/.test(p.nonce)
  )
    return false
  const b = p.body
  if (b?.kind === 'twap')
    return termsOK(b.terms, owner) && typeof b.stamp === 'string' && /^[a-f0-9]{64}$/.test(b.stamp)
  return (
    b?.kind === 'twap_control' &&
    uid(b.id) &&
    ['pause', 'resume', 'cancel'].includes(b.action) &&
    count(b.revision)
  )
}
export function validReply(r, p) {
  if (
    !validPending(p, p?.owner) ||
    r?.kind !== 'twap' ||
    r.owner !== p.owner ||
    !time(r.atMs) ||
    !count(r.revision)
  )
    return false
  const b = p.body,
    first = b.kind === 'twap',
    s = first ? 'create' : b.action
  const state = { create: 'running', resume: 'running', pause: 'paused', cancel: 'cancelled' }[s]
  return (
    r.id === (first ? b.terms.id : b.id) &&
    r.action === s &&
    r.state === state &&
    (s === 'cancel' ? r.nextMs === 0 : time(r.nextMs)) &&
    (first
      ? r.revision === 0 &&
        r.atMs >= b.terms.previewMs &&
        r.atMs < b.terms.expiresMs &&
        r.nextMs === r.atMs + b.terms.spec.delay * 1000
      : r.revision > b.revision)
  )
}
