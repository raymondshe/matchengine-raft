import Decimal from 'decimal.js'
import { useBatchSubmission } from './batchSubmission.js'

// The server accumulates per-symbol quantities in i128, with eight decimal places.
const Quantity = Decimal.clone({ precision: 48 })
export const batchStates = { running: '正在平仓', done: '处理完成', stopped: '已停止' }
export const legStates = {
  waiting: '等待执行',
  filled: '已成交',
  partial: '部分成交',
  unfilled: '未成交',
  settled: '执行前已结算',
  carried: '已转入承接仓位',
  stopped: '已停止'
}
export const sideName = (side) => (side === 'long' ? '多仓' : '空仓')
const validAmount = (v) => typeof v === 'string' && /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(v)
const validState = (state) => Object.prototype.hasOwnProperty.call(batchStates, state)
const validDirection = (row) =>
  ['BTC', 'ETH', 'BNB', 'SOL'].includes(row?.symbol) && ['long', 'short'].includes(row.side)

export function validBatchQuote(q, owner) {
  if (
    !q ||
    q.owner !== owner ||
    q.wallet !== 'futures' ||
    !Array.isArray(q.positions) ||
    !Number.isSafeInteger(q.serverTime) ||
    !Number.isInteger(q.orders) ||
    q.orders < 0 ||
    !Number.isInteger(q.conditions) ||
    q.conditions < 0 ||
    !validAmount(q.released)
  )
    return false
  const a = q.authorization
  if (!a && !q.reason) return false
  if (
    a &&
    (!/^[a-f0-9]{64}$/.test(a.signature) ||
      !Number.isSafeInteger(a.terms?.expiresMs) ||
      !/^[a-f0-9]{64}$/.test(a.terms.revision) ||
      a.terms.expiresMs <= q.serverTime ||
      !Array.isArray(a.terms?.limits) ||
      a.terms.limits.length !== q.positions.length)
  )
    return false
  return q.positions.every((r, i) => {
    if (
      !validDirection(r) ||
      !validAmount(r.quantity) ||
      !new Quantity(r.quantity).gt(0) ||
      !Number.isInteger(r.lots) ||
      r.lots < 1
    )
      return false
    if (!a) return true
    const limit = a.terms.limits[i]
    return (
      validAmount(r.bound) &&
      new Quantity(r.bound).gt(0) &&
      limit?.symbol === r.symbol &&
      limit.isLong === (r.side === 'long') &&
      limit.price === r.bound
    )
  })
}
export function validBatchDetail(r, owner, id, view, filter) {
  return (
    r?.viewer === owner &&
    r.batch?.owner === owner &&
    r.batch.id === id &&
    validState(r.batch.state) &&
    r.view === view &&
    r.filter === filter &&
    Array.isArray(r.items) &&
    Array.isArray(r.totals) &&
    r.totals.every(
      (t) =>
        validDirection(t) &&
        Number.isSafeInteger(t.lots) && t.lots > 0 &&
        Number.isSafeInteger(t.waiting) && t.waiting >= 0 &&
        [t.quantity, t.filled, t.otherClosed, t.remaining].every(validAmount) &&
        new Quantity(t.quantity).eq(new Quantity(t.filled).plus(t.otherClosed).plus(t.remaining))
    )
  )
}

export function useCloseAllActions(owner, deps) {
  return useBatchSubmission(owner, deps, {
    label: '平仓', prefix: 'exchange.futures.closeAll.v1.', command: 'position_close_all',
    receipt: '/positions/close-all/receipt', lookupBody: (_, abandon) => ({ abandon }),
    newKey: deps.newKey, validQuote: validBatchQuote,
    validResult: (batch, uid) => !!batch?.id && batch.owner === uid && validState(batch.state)
  })
}
