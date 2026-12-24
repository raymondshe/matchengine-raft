// The staff desk uses BigInt. uni-app supplies a high precision Decimal clone.
// Validate the amounts in ledger atoms. The rendered VWAP loses precision.
const decimal = /^-?(?:0|[1-9]\d{0,30})(?:\.\d{0,7}[1-9])?$/
const uuid = (s) => typeof s === 'string' && /^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/i.test(s)
const legName = { takeProfit: '止盈', stopLoss: '止损', trailingStop: '跟踪止损' }
export function reviewModel(Decimal) {
  const int = (s) => (Decimal ? new Decimal(s) : BigInt(s))
  const add = (a, b) => (Decimal ? a.plus(b) : a + b)
  const sub = (a, b) => (Decimal ? a.minus(b) : a - b)
  const mul = (a, b) => (Decimal ? a.times(b) : a * b)
  const div = (a, b) => (Decimal ? a.dividedToIntegerBy(b) : a / b)
  const eq = (a, b) => (Decimal ? a.eq(b) : a === b)
  const zero = int(0),
    scale = int(100000000)
  const atoms = (s, kind = 'signed') => {
    if (
      typeof s !== 'string' ||
      !decimal.test(s) ||
      s === '-0' ||
      (kind !== 'signed' && s.startsWith('-')) ||
      (kind === 'positive' && s === '0')
    )
      throw Error('结算金额格式异常')
    const [w, f = ''] = s.split('.')
    return int(w + f.padEnd(8, '0'))
  }
  const pos = (s) => atoms(s, 'positive'),
    money = (s) => atoms(s, 'money')
  function validate(s, order, symbol, plan) {
    if (s?.exitReview === undefined) return true
    const r = s.exitReview
    if (
      !r ||
      s.complete !== true ||
      s.asset !== 'USDT' ||
      s.unlinked !== '0' ||
      !uuid(r.order) ||
      r.order !== order ||
      !uuid(r.plan) ||
      !['BTC', 'ETH', 'SOL', 'BNB'].includes(symbol) ||
      symbol !== r.symbol ||
      !['long', 'short'].includes(r.side) ||
      !Object.prototype.hasOwnProperty.call(legName, r.leg) ||
      !['mark', 'contract'].includes(r.workingType) ||
      !Number.isSafeInteger(r.observedMs) ||
      r.observedMs < 1 ||
      typeof r.carried !== 'boolean' ||
      typeof r.weightedAtoms !== 'string' ||
      !/^[1-9]\d{0,37}$/.test(r.weightedAtoms)
    )
      return false
    if (
      plan &&
      (plan.id !== r.plan ||
        plan.order?.id !== order ||
        plan.side !== r.side ||
        plan.leg !== r.leg ||
        plan.workingType !== r.workingType ||
        plan.observedMs !== r.observedMs ||
        plan.observedPrice !== r.observed ||
        (r.leg === 'trailingStop' ? plan.trailing?.stopPrice : plan[r.leg]?.trigger) !== r.trigger ||
        !!plan.coverage?.parent !== r.carried)
    )
      return false
    const long = r.side === 'long',
      qty = pos(s.quantity),
      entry = pos(r.entry),
      line = pos(r.trigger),
      observed = pos(r.observed)
    const weighted = int(r.weightedAtoms),
      real = atoms(s.realizedPnl),
      insurance = money(s.insurance),
      fee = money(s.fee),
      bnb = money(r.bnbValue)
    const equivalent = add(fee, bnb)
    if (s.bnbFee === undefined) {
      if (!eq(bnb, zero)) return false
    } else pos(s.bnbFee)
    const sign = (x) => (long ? x : sub(zero, x))
    const gross = (q, p, e) => div(sign(mul(q, sub(p, e))), scale)
    const pricePnl = div(sign(sub(weighted, mul(qty, entry))), scale)
    const ref = gross(qty, observed, entry),
      base = gross(qty, line, entry)
    const net = sub(add(real, insurance), equivalent)
    if (
      (long === (r.leg === 'takeProfit')
        ? Decimal
          ? observed.lt(line)
          : observed < line
        : Decimal
          ? observed.gt(line)
          : observed > line) ||
      !eq(pos(s.averagePrice), div(add(weighted, div(qty, int(2))), qty)) ||
      !eq(atoms(r.linePnl), base) ||
      !eq(atoms(r.referenceEffect), sub(ref, base)) ||
      !eq(atoms(r.executionEffect), sub(pricePnl, ref)) ||
      !eq(atoms(r.settlementEffect), sub(real, pricePnl)) ||
      !eq(atoms(r.net), net) ||
      !eq(atoms(s.walletChange), add(money(s.margin), add(net, bnb)))
    )
      return false
    const x = r.estimate
    if (plan?.triggerEstimates?.[r.leg]) {
      const terms = plan.triggerEstimates[r.leg]
      if (!x || ['net', 'quantity', 'entry', 'takerPpm'].some((k) => x[k] !== terms[k])) return false
    }
    if (x === undefined) return true
    if (
      !x ||
      r.leg === 'trailingStop' ||
      !Number.isSafeInteger(x.takerPpm) ||
      x.takerPpm < 0 ||
      x.takerPpm > 1000000 ||
      (!r.carried && x.entry !== r.entry)
    )
      return false
    const initial = pos(x.entry),
      size = pos(x.quantity)
    const quote = (q) => div(mul(div(mul(q, line), scale), int(x.takerPpm)), int(1000000))
    const comparable = sub(gross(qty, line, initial), quote(qty))
    return (
      eq(atoms(x.net), sub(gross(size, line, initial), quote(size))) &&
      eq(money(x.feeAtFilled), quote(qty)) &&
      eq(atoms(x.netAtFilled), comparable) &&
      eq(atoms(x.entryEffect), sub(base, gross(qty, line, initial))) &&
      eq(atoms(x.feeEffect), sub(quote(qty), equivalent)) &&
      eq(atoms(x.difference), sub(net, comparable))
    )
  }
  return (s, order, symbol, plan) => {
    try {
      return validate(s, order, symbol, plan) === true
    } catch {
      return false
    }
  }
}

export function partialOrderLabel(f) {
  if (!f?.filled || !f.remaining || f.filled === '0' || f.remaining === '0') return ''
  if (f.state === 'cancelled') return '部分成交，余量已撤'
  if (f.state === 'open') return '部分成交，余量挂单中'
  if (f.state === 'expired') return '部分成交，余量到期'
  return ''
}
export const signedEffect = (n) => (n === '0' || n.startsWith('-') ? n : '+' + n)
export function reviewTitle(r) {
  return (r.carried ? '接续仓 · ' : '') + legName[r.leg] + (r.side === 'long' ? '平多' : '平空')
}
export function reviewRows(s) {
  const r = s.exitReview,
    x = r.estimate,
    unit = ' USDT'
  const rows = []
  if (x) {
    rows.push(['原试算 · ' + x.quantity + ' ' + r.symbol, x.net + unit])
    rows.push(['按成交量试算', x.netAtFilled + unit])
    if (x.entryEffect !== '0') rows.push(['换手入场价影响', signedEffect(x.entryEffect) + unit])
  } else rows.push(['按触发价计算的毛盈亏', r.linePnl + unit])
  rows.push(
    ['行情越线影响', signedEffect(r.referenceEffect) + unit],
    ['成交价影响', signedEffect(r.executionEffect) + unit]
  )
  if (r.settlementEffect !== '0') rows.push(['结算调整', signedEffect(r.settlementEffect) + unit])
  if (s.insurance !== '0') rows.push(['保险到账', signedEffect(s.insurance) + unit])
  if (x) rows.push(['手续费差额影响', signedEffect(x.feeEffect) + unit])
  else if (s.fee !== '0') rows.push(['实扣手续费', '-' + s.fee + unit])
  if (s.bnbFee) rows.push([x ? '其中 BNB 折合' : 'BNB 抵扣成本', (x ? '' : '-') + r.bnbValue + unit])
  return rows
}
export function reviewNote(s) {
  const r = s.exitReview
  return (
    '仅计本单已成交的 ' +
    s.quantity +
    ' ' +
    r.symbol +
    '，不含释放的保证金、开仓费和资金费。' +
    (r.estimate ? '按原入场价和吃单费率重算同量预估。' : '') +
    (s.bnbFee ? 'BNB 按每笔抵扣时的价格折算，已计入净盈亏。' : '') +
    (r.carried ? '仅统计本段接续仓，不含换手前已结算的盈亏。' : '')
  )
}
