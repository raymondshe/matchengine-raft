import Decimal from 'decimal.js'

const Amount = Decimal.clone({ precision: 48 })
export const defaultPrevention = 'EXPIRE_MAKER'
export const preventionNames = {
  EXPIRE_MAKER: '原挂单到期',
  EXPIRE_TAKER: '新单到期',
  EXPIRE_BOTH: '双方到期',
  DECREMENT: '双方等量减单'
}
export const preventionDescriptions = {
  EXPIRE_MAKER: '撤回本人的对向挂单余量，新单继续按盘口撮合。',
  EXPIRE_TAKER: '结束新单的剩余数量，保留本人的对向挂单。',
  EXPIRE_BOTH: '同时结束新单和相遇挂单的剩余数量。',
  DECREMENT: '双方各扣除可相遇的数量，余量继续撮合或挂单。'
}
export const preventionModes = (venue) =>
  Object.keys(preventionNames).filter((k) => venue === 'spot' || k !== 'DECREMENT')
export function checkPrevention(venue, mode) {
  if (!preventionModes(venue).includes(mode)) throw Error('请选择当前市场支持的自成交保护方式')
  return mode
}
const fixed = (n) => typeof n === 'string' && /^(0|[1-9]\d*)(\.\d{1,8})?$/.test(n)
export function matchesOrderQuantity(filled, remaining, prevented, original) {
  return (
    [filled, remaining, prevented, original].every(fixed) &&
    new Amount(filled).plus(remaining).plus(prevented).eq(original)
  )
}
export function validPrevention(event, owner, order) {
  if (
    !event ||
    event.owner !== owner ||
    !owner ||
    typeof event.id !== 'string' ||
    !event.id ||
    typeof event.seq !== 'string' ||
    !/^[1-9]\d*$/.test(event.seq) ||
    !['spot', 'perp'].includes(event.venue) ||
    !preventionModes(event.venue).includes(event.mode) ||
    !['BTC', 'ETH', 'BNB', 'SOL'].includes(event.symbol) ||
    !Number.isSafeInteger(event.createdMs) ||
    event.createdMs <= 0 ||
    ![event.price, event.takerLimit, event.overlap].every((v) => fixed(v) && new Amount(v).gt(0))
  )
    return false
  const { taker, maker } = event
  for (const leg of [taker, maker]) {
    if (
      !leg?.id ||
      !['buy', 'sell'].includes(leg.side) ||
      ![leg.before, leg.after, leg.prevented, leg.released, leg.repaid].every(fixed) ||
      (leg.loanReceipt !== null &&
        (typeof leg.loanReceipt !== 'string' ||
          !leg.loanReceipt ||
          typeof leg.wallet !== 'string' ||
          !leg.wallet.startsWith('margin:'))) ||
      (leg.loanReceipt !== null) !== new Amount(leg.repaid).gt(0) ||
      !new Amount(leg.after).plus(leg.prevented).eq(leg.before) ||
      new Amount(leg.repaid).gt(leg.released) ||
      leg.asset !== (event.venue === 'perp' || leg.side === 'buy' ? 'USDT' : event.symbol) ||
      (event.venue === 'perp'
        ? leg.wallet !== 'futures'
        : !['spot', 'margin:' + event.symbol].includes(leg.wallet))
    )
      return false
  }
  const overlap = Amount.min(taker.before, maker.before)
  const sizes = {
    EXPIRE_MAKER: ['0', maker.before],
    EXPIRE_TAKER: [taker.before, '0'],
    EXPIRE_BOTH: [taker.before, maker.before],
    DECREMENT: [overlap, overlap]
  }[event.mode]
  return (
    (!order || [taker.id, maker.id].includes(order)) &&
    taker.id !== maker.id &&
    taker.side !== maker.side &&
    (taker.side === 'buy'
      ? new Amount(event.price).lte(event.takerLimit)
      : new Amount(event.price).gte(event.takerLimit)) &&
    overlap.eq(event.overlap) &&
    new Amount(taker.prevented).eq(sizes[0]) &&
    new Amount(maker.prevented).eq(sizes[1]) &&
    (event.oco === null || (event.venue === 'spot' && !!event.oco?.id && fixed(event.oco.released) &&
      (event.oco.repaid===undefined ? event.oco.loanReceipt===undefined :
        maker.wallet==='margin:'+event.symbol && fixed(event.oco.repaid) && new Amount(event.oco.repaid).lte(event.oco.released) &&
        (event.oco.repaid==='0' ? event.oco.loanReceipt===null : typeof event.oco.loanReceipt==='string' && !!event.oco.loanReceipt))))
  )
}
