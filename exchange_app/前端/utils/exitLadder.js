import Decimal from 'decimal.js'
import { exitCommand, exitDraft, exitLegs, aboveReference, validExitPlan } from './positionExits.js'
import { validFeeRates } from './tradeFees.js'
import { validQuotaReceipt } from './orderLimits.js'
import { defaultPrevention } from './selfTrade.js'
import { venueSymbols } from './venueMarkets.js'

const D = Decimal.clone({ precision: 44 })
const hash = (s) => typeof s === 'string' && /^[0-9a-f]{64}$/.test(s)
export const batchId = (s) => typeof s === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(s)
const amount = (s) => typeof s === 'string' && /^(?:\d{1,10}(?:\.\d{0,4})?|\.\d{1,4})$/.test(s)
export const ladderModes = { both: '止盈止损', takeProfit: '仅止盈', stopLoss: '仅止损' }
export const includesLeg = (mode, key) => mode === 'both' || mode === key
export const validLevel = (p, owner, group) =>
  !!(
    validExitPlan(p) &&
    p.strategy === 'fixed' &&
    p.owner === owner &&
    p.quantity &&
    Number.isInteger(p.tier) &&
    p.tier > 0 &&
    p.tier <= 5 &&
    batchId(p.ladder) &&
    p.ladder === group
  )
export function validLadder(r, owner) {
  const a = r?.exitLadder
  return !!(
    a &&
    r.selected &&
    r.selected.id === r.exitContract &&
    hash(a.version) &&
    Array.isArray(a.levels) &&
    a.levels.length <= 5 &&
    a.levels.every(
      (p, i, list) =>
        validLevel(p, owner, list[0]?.ladder) &&
        p.state === 'armed' &&
        p.side === r.selected.side &&
        p.contract === r.selected.id &&
        p.symbol + 'USDT' === r.symbol &&
        (!p.coverage || p.coverage.cap !== '0') &&
        (!i || p.tier > list[i - 1].tier)
    )
  )
}
export function ladderLines(levels) {
  const rows = new Map()
  for (const p of levels || []) {
    if (p.state !== 'armed') continue
    for (const [kind, name] of exitLegs) {
      const price = p[kind]?.trigger
      if (!price) continue
      const key = [kind, price, p.workingType].join('/')
      const r = rows.get(key) || {
        kind,
        name,
        price,
        tiers: [],
        source: p.workingType === 'contract' ? '成交' : '标记'
      }
      r.tiers.push(p.tier)
      rows.set(key, r)
    }
  }
  return [...rows.values()].map((r) => ({
    kind: r.kind,
    price: r.price,
    label: r.name + (r.tiers.length === 1 ? r.tiers[0] : '×' + r.tiers.length) + '·' + r.source
  }))
}

export function allocation(free, n, percent = 100) {
  if (
    !amount(free) ||
    !Number.isInteger(n) ||
    n < 2 ||
    n > 5 ||
    !Number.isInteger(percent) ||
    percent < 1 ||
    percent > 100
  )
    throw Error('请核对数量、比例和档数')
  const units = new D(free).times(10000).times(percent).div(100).floor()
  if (units.lt(n)) throw Error('数量不足，每档至少 0.0001')
  const share = units.div(n).floor(),
    extra = units.mod(n).toNumber()
  return Array.from({ length: n }, (_, i) =>
    share
      .plus(i < extra ? 1 : 0)
      .div(10000)
      .toFixed()
  )
}
export function totalSize(levels) {
  if (!Array.isArray(levels) || levels.some((x) => !amount(x.quantity))) return ''
  return levels.reduce((s, l) => s.plus(l.quantity), new D(0)).toFixed()
}
export function spreadPrices(d, price, side, step) {
  if (!/^(?:\d{1,2}(?:\.\d{1,3})?|\.\d{1,3})$/.test(step) || !new D(step).gt(0))
    throw Error('请输入正数间距，最多三位小数')
  if (!price || !new D(price).gt(0)) throw Error('等待触发行情')
  const ref = new D(price),
    rows = d.levels.map((_, i) => {
      const row = {}
      for (const [key] of exitLegs)
        if (includesLeg(d.mode, key)) {
          const above = aboveReference(side, key)
          const value = ref
            .times(new D(1).plus(new D(step).times(above ? i + 1 : -i - 1).div(100)))
            .toDecimalPlaces(2, above ? D.ROUND_UP : D.ROUND_DOWN)
          if (value.lte(0)) throw Error('价格过低，请减小间距')
          row[key] = value.toFixed()
        }
      return row
    })
  for (let i = 1; i < rows.length; i++)
    if (JSON.stringify(rows[i]) === JSON.stringify(rows[i - 1])) throw Error('小于价格档位，请加大间距')
  return rows
}
export function levelDraft(lot, p) {
  const { quantity, takeProfit, stopLoss } = exitDraft(lot, p, 'mark')
  return { quantity, takeProfit, stopLoss }
}
export function ladderDraft(info) {
  const lot = info.selected,
    a = info.exitLadder.levels,
    first = a[0]
  const levels = a.map((p) => levelDraft(lot, p))
  if (!levels.length) {
    const parts = Number(lot.closeable) >= 0.0002 ? allocation(lot.closeable, 2) : ['', '']
    for (const quantity of parts) levels.push({ ...levelDraft(lot), quantity })
  } else if (levels.length === 1) levels.push(levelDraft(lot))
  return {
    version: info.exitLadder.version,
    mode:
      !first || (first.takeProfit && first.stopLoss) ? 'both' : first.takeProfit ? 'takeProfit' : 'stopLoss',
    workingType: first?.workingType || 'mark',
    priceProtect: !!first?.exitProtection,
    followPosition: first ? !!first.coverage : true,
    selfTradePreventionMode: first?.selfTradePreventionMode || defaultPrevention,
    levels
  }
}
export function buildLadder(d, info, owner, symbol, quota) {
  if (!validLadder(info, owner) || d.version !== info.exitLadder.version || info.symbol !== symbol + 'USDT')
    throw Error('仓位或分档已更新，请重新载入')
  if (!validFeeRates(info.feeSchedule)) throw Error('费率尚未同步')
  if (quota?.owner !== owner || quota.wallet !== 'futures' || quota.symbol !== symbol)
    throw Error('请刷新委托名额')
  if (
    !Object.prototype.hasOwnProperty.call(ladderModes, d.mode) ||
    d.levels.length < 2 ||
    d.levels.length > 5
  )
    throw Error('请选择 2 至 5 档')
  const prior = info.exitLadder.levels
  const shared = {
    workingType: d.workingType,
    priceProtect: d.priceProtect,
    followPosition: d.followPosition,
    selfTradePreventionMode: d.selfTradePreventionMode
  }
  const levels = d.levels.map((row, i) => {
    try {
      const item = { ...exitDraft(info.selected, null, d.workingType), ...shared, ...row, sizeMode: 'fixed' }
      for (const [k] of exitLegs) {
        if (!includesLeg(d.mode, k)) item[k] = { trigger: '', execution: 'market' }
        else if (!item[k].trigger) throw Error(k === 'takeProfit' ? '请输入止盈价' : '请输入止损价')
      }
      const { quantity, takeProfit, stopLoss } = exitCommand(item, { ...info, exitPlan: null }, symbol)
      return { quantity, takeProfit, stopLoss }
    } catch (e) {
      throw Error('第 ' + (i + 1) + ' 档 · ' + e.message)
    }
  })
  for (let i = 1; i < levels.length; i++) {
    let different = false
    for (const [k] of exitLegs)
      if (levels[i][k]) {
        const delta = new D(levels[i][k].trigger).cmp(levels[i - 1][k].trigger)
        if (aboveReference(info.selected.side, k) ? delta < 0 : delta > 0)
          throw Error('第 ' + (i + 1) + ' 档触发价需按由近到远排列')
        if (delta) different = true
      }
    if (!different) throw Error('相邻两档的触发价不能完全相同')
  }
  if (new D(totalSize(levels)).gt(info.selected.closeable)) throw Error('合计数量超过可平数量')
  return {
    kind: 'position_exit',
    symbol,
    contract: info.selected.id,
    strategy: 'ladder',
    levels,
    ...shared,
    ...(d.priceProtect ? { ruleRevision: info.exitPriceProtection.revision } : {}),
    expectedLadder: d.version,
    feeRevision: info.feeSchedule.revision,
    orderLimitRevision: quota.rule.revision,
    replaceLevels: prior.map((x) => x.id)
  }
}
export function validLadderAck(r, owner, b) {
  if (!r || r.owner !== owner || !batchId(r.id)) return false
  if (b.kind === 'cancel_position_exit')
    return (
      r.id === b.id &&
      r.state === 'cancelled' &&
      r.scope === 'ladder' &&
      Number.isSafeInteger(r.cancelled) &&
      r.cancelled >= 1
    )
  return (
    r.strategy === 'ladder' &&
    r.contract === b.contract &&
    r.symbol === b.symbol &&
    r.workingType === b.workingType &&
    r.state === 'armed' &&
    r.quantity === totalSize(b.levels) &&
    amount(r.closeable) &&
    new D(r.closeable).gte(r.quantity) &&
    validQuotaReceipt(r.orderCapacity, 'futures', b.symbol) &&
    r.orderCapacity.kind === 'position_exit' &&
    r.orderCapacity.revision === b.orderLimitRevision &&
    JSON.stringify(r.replaced) === JSON.stringify(b.replaceLevels) &&
    Array.isArray(r.exitLevels) &&
    r.exitLevels.length === b.levels.length &&
    r.id === r.exitLevels[0]?.id &&
    r.exitLevels.every(
      (p, i) =>
        batchId(p?.id) &&
        p.contract === b.contract &&
        p.owner === owner &&
        p.tier === i + 1 &&
        p.quantity === b.levels[i].quantity &&
        p.state === 'armed' &&
        hash(p.termsDigest) &&
        (b.followPosition ? p.followPosition === true && hash(p.coverageTerms) : !p.followPosition) &&
        (b.priceProtect ? p.exitProtection?.revision === b.ruleRevision : !p.exitProtection)
    ) &&
    new Set(r.exitLevels.map((p) => p.id)).size === r.exitLevels.length
  )
}
export function validLadderPending(p, owner) {
  const b = p?.body
  return !!(
    owner &&
    p?.owner === owner &&
    typeof p.key === 'string' &&
    typeof p.nonce === 'string' &&
    /^[-\w]{12,96}$/.test(p.nonce) &&
    ((b?.kind === 'cancel_position_exit' && b.scope === 'ladder' && batchId(b.id)) ||
      (b?.kind === 'position_exit' &&
        b.strategy === 'ladder' &&
        venueSymbols.perp.includes(b.symbol) &&
        batchId(b.contract) &&
        hash(b.expectedLadder) &&
        Array.isArray(b.levels) &&
        b.levels.length >= 2 &&
        b.levels.length <= 5 &&
        b.levels.every((x) => amount(x?.quantity))))
  )
}
export const ladderSlot = (api, owner, symbol) => 'exchange.exitLadder.v1.' + api + '.' + owner + '.' + symbol
export function pendingLink(p, owner, symbol) {
  if (!validLadderPending(p, owner) || !venueSymbols.perp.includes(symbol)) return null
  const b = p.body
  if (b.kind === 'cancel_position_exit') return { symbol, section: 'group', order: b.id }
  return b.symbol === symbol ? { symbol, order: b.contract } : null
}
export function ladderTotals(items) {
  let filled = new D(0),
    resting = new D(0)
  const active = new Set()
  for (const x of items) {
    if (x.state === 'armed') active.add(x.tier)
    if (x.order) {
      filled = filled.plus(x.order.filled)
      if (x.order.state === 'open') resting = resting.plus(x.order.remaining)
    }
  }
  return { filled: filled.toFixed(), resting: resting.toFixed(), active: active.size }
}
// 16 px per label and a 1 px gap, plus the indicator legend and time axis.
// Match the chart's two optional panes without expanding the plain market view.
export function ladderPlotHeight(count, volume, oscillator) {
  return 17 * count + 55 + (volume ? 57 : 0) + (oscillator ? 75 : 0)
}
