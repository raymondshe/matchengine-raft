import {validQuoteReceipt} from './quoteMarket.js'
import Decimal from 'decimal.js'
import {validBnbDiscount} from './tradeFees.js'

const Amount = Decimal.clone({precision:80})
const number = s => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const unsigned = s => typeof s === 'string' && s.length <= 42 && /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(s)
const signed = s => typeof s === 'string' && unsigned(s.startsWith('-') ? s.slice(1) : s)
const same = (a,b) => new Amount(a).eq(b)
export function validDelivery(r, expected) {
  if (!r || r.owner !== expected.owner || !number(r.fill) || typeof r.order !== 'string' || !r.order ||
      (expected.order && r.order !== expected.order) || (expected.fill && r.fill !== expected.fill) ||
      !['BTC','ETH','BNB','SOL'].includes(r.symbol) || !['buy','sell'].includes(r.side) ||
      !['spot','margin:'+r.symbol].includes(r.wallet) || !['s','ms'].includes(r.precision) ||
      !Number.isSafeInteger(r.atMs) || r.atMs<=0 || ![null,'maker','taker'].includes(r.role) ||
      ![r.price,r.quantity,r.quoteAmount].every(unsigned) || !new Amount(r.price).gt(0) || !new Amount(r.quantity).gt(0) ||
      !same(new Amount(r.price).times(r.quantity).toDecimalPlaces(8,Decimal.ROUND_DOWN),r.quoteAmount) ||
      !Array.isArray(r.movements) || !Array.isArray(r.repayments)) return false
  if (r.evidence==='legacyUnlinked') return !expected.movement && !r.incoming && !r.outgoing && !r.movements.length && !r.repayments.length
  if (r.quoteOrder != null && (r.role!=='taker' || !validQuoteReceipt(r.quoteOrder,r.symbol,r.side) ||
      new Amount(r.quoteOrder.gross).lt(r.quoteAmount) || new Amount(r.quoteOrder.baseFilled).lt(r.quantity))) return false
  const i=r.incoming,o=r.outgoing,buy=r.side==='buy'
  if (!['posted','feeJournal'].includes(r.evidence) || !i || !o || typeof r.repaymentComplete!=='boolean' ||
      i.asset!==(buy?r.symbol:'USDT') || o.asset!==(buy?'USDT':r.symbol) ||
      ![i.gross,i.fee,i.net,i.repaid,o.spent,o.fromHeld,o.released,o.repaid].every(unsigned) ||
      !same(i.gross,buy?r.quantity:r.quoteAmount) || !same(o.spent,buy?r.quoteAmount:r.quantity) ||
      !same(new Amount(i.net).plus(i.fee),i.gross) || !same(new Amount(o.spent).plus(o.released),o.fromHeld) ||
      new Amount(i.repaid).gt(i.net) || new Amount(o.repaid).gt(o.released)) return false
  const proceeds=r.proceeds
  if (proceeds!=null && (!buy || r.wallet!=='spot' || !r.repaymentComplete || !same(i.repaid,0) ||
      ![proceeds.locked,proceeds.feeFromBalance,proceeds.feeFromProceeds].every(unsigned) ||
      !same(new Amount(proceeds.locked).plus(proceeds.feeFromProceeds),i.gross) ||
      !same(new Amount(proceeds.feeFromBalance).plus(proceeds.feeFromProceeds),i.fee))) return false
  for (const [amount,subtotal] of [[i,proceeds?0:i.net],[o,o.released]]) {
    if (r.repaymentComplete ? !unsigned(amount.available) || !same(new Amount(amount.available).plus(amount.repaid),subtotal) : amount.available!==null) return false
  }
  if (r.repaymentComplete && r.bnbDiscount?.refundMovement) {
    if (!unsigned(i.afterRefundAvailable) || !same(new Amount(i.available).plus(i.fee),i.afterRefundAvailable)) return false
  } else if (i.afterRefundAvailable!==undefined) return false
  const byId=new Map(), byKind=new Map()
  for (const m of r.movements) {
    if (!m || !number(m.seq) || byId.has(m.seq) || ![i.asset,o.asset].includes(m.asset) || ![m.freeDelta,m.heldDelta].every(signed)) return false
    const b=m.balance
    if (!b || ![b.freeBefore,b.freeAfter,b.heldBefore,b.heldAfter].every(unsigned) ||
        !same(new Amount(b.freeBefore).plus(m.freeDelta),b.freeAfter) || !same(new Amount(b.heldBefore).plus(m.heldDelta),b.heldAfter)) return false
    byId.set(m.seq,m)
    if (m.kind!=='逐仓还款') {
      if (byKind.has(m.kind)) return false
      byKind.set(m.kind,m)
    }
  }
  function matches(m,asset,free,held){return m?.asset===asset && same(m.freeDelta,free) && same(m.heldDelta,held)}
  if (!matches(byKind.get(buy?'买入成交扣款':'卖出成交交割'),o.asset,o.released,new Amount(o.fromHeld).neg()) ||
      !matches(byKind.get(buy?'买入成交交割':'卖出成交到账'),i.asset,i.gross,0)) return false
  const fee=new Amount(i.fee)
  if (!fee.isZero() && !matches(byKind.get('成交手续费'),i.asset,fee.neg(),0)) return false
  if (proceeds) {
    const before=byKind.get('买入成交交割').balance.freeBefore
    const fromIncome=r.symbol==='BNB' || fee.gt(before)
    if (!same(proceeds.feeFromProceeds,fromIncome?fee:0)) return false
    if (same(proceeds.locked,0)) {
      if (proceeds.movement!==null) return false
    } else {
      const lock=byKind.get('组合委托锁定成交所得')
      if (!lock || lock.seq!==proceeds.movement || !matches(lock,i.asset,new Amount(proceeds.locked).neg(),proceeds.locked)) return false
    }
  }
  if (byKind.size!==(fee.isZero()?2:3)+(proceeds?.movement?1:0)) return false
  let incoming=new Amount(0), refund=new Amount(0)
  const seen=new Set(),events=new Set()
  for (const p of r.repayments) {
    if (!p || !number(p.event) || events.has(p.event) || seen.has(p.movement) || !['fill','price_improvement'].includes(p.source) ||
        p.asset!==(p.source==='fill'?i.asset:o.asset) || ![p.amount,p.principal,p.interest].every(unsigned) ||
        !same(new Amount(p.principal).plus(p.interest),p.amount) || new Amount(p.amount).isZero() ||
        byId.get(p.movement)?.kind!=='逐仓还款' || !matches(byId.get(p.movement),p.asset,new Amount(p.amount).neg(),0)) return false
    events.add(p.event);seen.add(p.movement)
    if (p.source==='fill') incoming=incoming.plus(p.amount)
    else refund=refund.plus(p.amount)
  }
  const extra = new Set()
  if (r.bnbDiscount) {
    const d=r.bnbDiscount
    if (!validBnbDiscount(d) || d.standardAsset!==i.asset || !Array.isArray(r.bnbMovements)) return false
    const applied=d.state==='applied', direct=r.wallet==='spot' && i.asset==='BNB'
    if (Boolean(d.refundMovement)!==(applied && r.wallet!=='spot') || !same(i.fee,
        applied && r.wallet==='spot' ? (direct?d.quotedBnb:'0') : d.standard)) return false
    for (const m of r.bnbMovements) {
      if (!m || !number(m.seq) || extra.has(m.seq) || !m.balance || ![m.freeDelta,m.heldDelta].every(signed) ||
          ![m.balance.freeBefore,m.balance.freeAfter,m.balance.heldBefore,m.balance.heldAfter].every(unsigned) ||
          !same(new Amount(m.balance.freeBefore).plus(m.freeDelta),m.balance.freeAfter) || !same(m.balance.heldBefore,m.balance.heldAfter)) return false
      if (m.seq===d.paymentMovement) {
        if (m.wallet!=='spot' || m.kind!==(direct?'成交手续费':'BNB抵扣成交手续费') || !matches(m,'BNB',new Amount(d.quotedBnb).neg(),0) ||
            (direct ? byKind.get('成交手续费')?.seq!==m.seq : byId.has(m.seq))) return false
      } else if (m.seq===d.refundMovement) {
        if (m.wallet!==r.wallet || m.kind!=='逐仓返还成交手续费' || byId.has(m.seq) || !matches(m,i.asset,d.standard,0)) return false
      } else return false
      extra.add(m.seq)
    }
    if (extra.size!==[d.paymentMovement,d.refundMovement].filter(Boolean).length) return false
  } else if (r.bnbMovements?.length) return false
  return byId.size===byKind.size+seen.size && same(incoming,i.repaid) && same(refund,o.repaid) &&
    (!expected.movement || byId.has(expected.movement) || extra.has(expected.movement))
}
