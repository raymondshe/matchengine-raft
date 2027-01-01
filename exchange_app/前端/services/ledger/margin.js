import Decimal from 'decimal.js'
import { D, round, year, spotFee, requireThat, amount, credit, flow } from './money.js'

export function marginDebt(m, now = Date.now()) {
  return m && m.debt
    ? round(
        D(m.debt).mul(
          D(1).plus(
            D('0.06')
              .mul(Math.max(0, now - m.at))
              .div(year)
          )
        )
      )
    : 0
}

export function marginAction(book, base, operation, quantity, market, now = Date.now()) {
  requireThat(['BTC', 'ETH', 'BNB', 'SOL'].includes(base), '币种不支持逐仓杠杆')
  const n = amount(quantity)
  const price = amount(market, '行情价格', 12)
  const m = book.margin[base] || { base, cash: 0, units: 0, debt: 0, at: now }
  book.margin[base] = m
  m.debt = marginDebt(m, now)
  m.at = now
  const valuable = D(m.cash).plus(price.mul(m.units))
  const collateral = valuable.minus(m.debt)
  let booked = n
  if (operation === 'deposit') {
    credit(book, 'spot', 'USDT', n.neg())
    m.cash = round(D(m.cash).plus(n))
  } else if (operation === 'withdraw') {
    requireThat(n.lte(m.cash) && valuable.minus(n).gte(D(m.debt).mul('1.5')), '可划出保证金不足')
    m.cash = round(D(m.cash).minus(n))
    credit(book, 'spot', 'USDT', n)
  } else if (operation === 'borrow') {
    requireThat(D(m.debt).plus(n).lte(collateral.mul(2)), '超过逐仓 3 倍模式可借额度')
    m.debt = round(D(m.debt).plus(n))
    m.cash = round(D(m.cash).plus(n))
  } else if (operation === 'repay') {
    const repayment = Decimal.min(n, m.debt)
    requireThat(repayment.gt(0) && repayment.lte(m.cash), '无可偿还负债或可用 USDT 不足')
    booked = repayment
    m.debt = round(D(m.debt).minus(repayment))
    m.cash = round(D(m.cash).minus(repayment))
  } else if (operation === 'buy') {
    const cost = n.mul(price)
    requireThat(cost.gte(5) && cost.lte(m.cash), '最低交易额为 5 USDT，且需有足够余额')
    m.cash = round(D(m.cash).minus(cost))
    booked = n.mul(D(1).minus(spotFee))
    m.units = round(D(m.units).plus(booked))
  } else if (operation === 'sell') {
    requireThat(n.lte(m.units) && n.mul(price).gte(5), '可卖数量不足或低于 5 USDT')
    m.units = round(D(m.units).minus(n))
    m.cash = round(D(m.cash).plus(n.mul(price).mul(D(1).minus(spotFee))))
  } else throw new Error('未知杠杆操作')
  const label = {
    deposit: '转入',
    withdraw: '转出',
    borrow: '借入',
    repay: '还款',
    buy: '买入',
    sell: '卖出'
  }[operation]
  flow(
    book,
    '逐仓' + label,
    'margin',
    ['buy', 'sell'].includes(operation) ? base : 'USDT',
    ['withdraw', 'repay', 'sell'].includes(operation) ? booked.neg() : booked,
    base + '/USDT',
    now
  )
  if (operation === 'deposit' || operation === 'withdraw')
    flow(
      book,
      '杠杆划转',
      'spot',
      'USDT',
      operation === 'deposit' ? n.neg() : n,
      base + '/USDT 逐仓',
      now
    )
}

export function settleMargin(book, quotes, now) {
  let changed = false
  for (const m of Object.values(book.margin)) {
    const q = quotes[m.base + 'USDT']
    if (!q || q.at < m.at || !m.debt) continue
    const debt = marginDebt(m, now)
    const assets = m.cash + m.units * q.price
    if (assets <= debt * 1.1) {
      m.cash = round(Decimal.max(0, D(assets).minus(debt)))
      m.units = 0
      m.debt = 0
      m.at = now
      flow(book, '杠杆模拟清算', 'margin', 'USDT', m.cash, m.base + '/USDT · 清算后可用', now)
      changed = true
    }
  }
  return changed
}
