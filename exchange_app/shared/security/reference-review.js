import { dualRules, dualSource, proofReader } from './dual-reference.js'
export const symbols = ['BTC', 'ETH', 'BNB', 'SOL']
export const reasons = Object.freeze({
  quotes: '已有永续标记价和指数价记录',
  contracts: '已有合约持仓或已平仓记录',
  orders: '已有永续委托',
  conditional: '已有合约条件单',
  queued: '有待应用的标记价',
  clearing: '有未完成的风控结算',
  alerts: '仍有生效中的标记价或指数价提醒',
  fundingObservations: '已有资金费采样',
  fundingSettlements: '已有资金费结算',
  fundingCover: '已有资金费自动补足授权',
  twap: '已有合约分时计划',
  scaled: '已有合约分批委托',
  bitget: '已绑定独立 Bitget 行情',
  unpairedMarks: '分界后已有其他来源的标记价',
  environment: '该账本环境不支持绑定双源'
})
const stamp = (n) => Number.isSafeInteger(n) && n >= 1000000000000 && n < 10000000000000
const rules = (r) => Object.entries(dualRules).every(([k, v]) => r?.[k] === v)
const four = (xs, test) =>
  Array.isArray(xs) &&
  xs.length === symbols.length &&
  xs.every((q, i) => q?.symbol === symbols[i] && test(q, i))
const proper = (h) =>
  Number.isSafeInteger(h?.rows) &&
  h.rows >= 0 &&
  (h.throughMs === 0 || stamp(h.throughMs)) &&
  stamp(h.cutoverMs)
const proof = proofReader()
function samples(items, t, legacy, allRequired) {
  let received
  if (!stamp(t)) return false
  let healthy = true
  if (
    !four(items, (q, i) => {
      if (typeof q.status === 'string') {
        healthy = false
        return !allRequired && q.status.length > 0 && Object.keys(q).length === 2
      }
      if (!proof.probe(q, q.symbol, t) || (received && q.receivedMs !== received)) return false
      received = q.receivedMs
      if (t - Math.min(q.bitget.atMs, q.mexc.atMs) > dualRules.maxLagMs || q.atMs <= legacy[i].throughMs)
        healthy = false
      return true
    })
  )
    return null
  return healthy
}
export function verifiedReview(v, owner, check = false) {
  try {
    if (
      !owner ||
      owner !== v?.owner ||
      !stamp(v.serverMs) ||
      !rules(v.rules) ||
      v.target !== dualSource ||
      !four(v.legacy, proper) ||
      !four(v.current, (q) => q.feed.source === v.source && typeof q.feed.status === 'string') ||
      !Array.isArray(v.blockers) ||
      !v.blockers.every((code) => Object.prototype.hasOwnProperty.call(reasons, code)) ||
      new Set(v.blockers).size !== v.blockers.length
    )
      return false
    const state =
      v.source === dualSource
        ? 'bound'
        : v.source === 'bitget-usdt-futures'
          ? 'bitget'
          : v.source === 'usd-m-premium-index'
            ? v.blockers.length
              ? 'blocked'
              : 'eligible'
            : ''
    if (
      !state ||
      state !== v.state ||
      (state === 'bitget' && v.environment !== 'c2c-sandbox') ||
      (['eligible', 'bound'].includes(state) && !['platform', 'c2c-sandbox'].includes(v.environment))
    )
      return false
    if (state === 'bound') {
      if (!stamp(v.boundMs) || v.boundMs > v.serverMs || v.blockers.length) return false
      const p = v.activation
      if (
        p !== null &&
        !(
          p.version === 1 &&
          p.environment === v.environment &&
          p.source === dualSource &&
          p.boundMs === v.boundMs &&
          rules(p.rules) &&
          four(
            p.legacy,
            (x, i) =>
              proper(x) &&
              /^[0-9a-f]{64}$/.test(x.sha256) &&
              ['rows', 'throughMs', 'cutoverMs'].every((k) => x[k] === v.legacy[i][k])
          ) &&
          samples(p.quotes, p.boundMs, p.legacy, true) === true
        )
      )
        return false
    } else if (v.activation !== null || v.boundMs !== null) return false
    const pre = v.preflight
    return check
      ? stamp(pre?.checkedMs) &&
          typeof pre.healthy === 'boolean' &&
          samples(pre.quotes, pre.checkedMs, v.legacy, false) === pre.healthy
      : pre === undefined
  } catch {
    return false
  }
}
