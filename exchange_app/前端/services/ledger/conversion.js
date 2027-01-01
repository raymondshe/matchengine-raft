import { D, round, amount, requireThat, credit, id, flow } from './money.js'

export function convertQuote(from, to, quantity, prices, now = Date.now()) {
  requireThat(from !== to, '请选择不同币种')
  const n = amount(quantity)
  requireThat(prices[from] > 0 && prices[to] > 0, '缺少兑换参考价')
  const rate = D(prices[from]).div(prices[to])
  const received = round(n.mul(rate))
  requireThat(received > 0, '兑换数量过小')
  return { from, to, quantity: n.toNumber(), received, rate: rate.toNumber(), expires: now + 15000 }
}

export function convert(book, quote, now = Date.now()) {
  requireThat(now < quote.expires, '报价已过期，请重新获取')
  credit(book, 'spot', quote.from, -quote.quantity)
  credit(book, 'spot', quote.to, quote.received)
  flow(book, '闪兑支出', 'spot', quote.from, -quote.quantity, '兑换为 ' + quote.to, now)
  flow(book, '闪兑到账', 'spot', quote.to, quote.received, '来自 ' + quote.from, now)
}

function nextDue(start, interval) {
  const date = new Date(start)
  if (interval === 'month') {
    const day = date.getDate()
    date.setDate(1)
    date.setMonth(date.getMonth() + 1)
    const end = new Date(date.getFullYear(), date.getMonth() + 1, 0).getDate()
    date.setDate(Math.min(day, end))
  } else date.setDate(date.getDate() + (interval === 'week' ? 7 : 1))
  return date.getTime()
}

export function createConversionPlan(book, input, prices, now = Date.now()) {
  const { from, to, mode, interval } = input
  const quote = convertQuote(from, to, input.quantity, prices, now)
  requireThat(['recurring', 'limit'].includes(mode), '无效的兑换计划')
  requireThat(['day', 'week', 'month'].includes(interval), '无效的执行周期')
  const target = mode === 'limit' ? amount(input.target, '目标汇率', 12).toNumber() : null
  if (mode === 'limit') credit(book, 'spot', from, -quote.quantity)
  else requireThat((book.wallets.spot[from] || 0) >= quote.quantity, '首期可用余额不足')
  const plan = {
    id: id(book, 'CV'),
    mode,
    from,
    to,
    quantity: quote.quantity,
    interval,
    target,
    at: now,
    due: mode === 'recurring' ? nextDue(now, interval) : now,
    status: 'active',
    executions: 0
  }
  book.strategies.unshift(plan)
  if (mode === 'limit' && quote.rate >= target) fillConversionPlan(book, plan, quote, now)
  return plan
}

function fillConversionPlan(book, plan, quote, now) {
  if (plan.mode === 'limit') {
    credit(book, 'spot', plan.to, quote.received)
    flow(book, '限价闪兑支出', 'spot', plan.from, -plan.quantity, plan.id, now)
    flow(book, '限价闪兑到账', 'spot', plan.to, quote.received, plan.id, now)
    plan.status = 'filled'
  } else {
    convert(book, quote, now)
    plan.due = nextDue(now, plan.interval)
  }
  plan.executions++
  plan.last = now
  plan.lastAmount = quote.received
}

export function settleConversions(book, quotes, now) {
  if (!book.strategies.some((p) => p.status === 'active')) return false
  let changed = false
  for (const p of book.strategies) {
    if (p.status !== 'active' || now < p.due) continue
    const usable = (asset) =>
      asset === 'USDT'
        ? 1
        : quotes[asset + 'USDT']?.at >= p.at && now - quotes[asset + 'USDT'].at <= 120000
          ? quotes[asset + 'USDT'].price
          : 0
    const prices = { [p.from]: usable(p.from), [p.to]: usable(p.to) }
    if (!(prices[p.from] > 0 && prices[p.to] > 0)) continue
    const q = convertQuote(p.from, p.to, p.quantity, prices, now)
    if (p.mode === 'limit' && q.rate < p.target) continue
    if (p.mode === 'recurring' && (book.wallets.spot[p.from] || 0) < p.quantity) {
      p.status = 'insufficient'
    } else fillConversionPlan(book, p, q, now)
    changed = true
  }
  return changed
}

export function resumeConversionPlan(book, planId, now = Date.now()) {
  const p = book.strategies.find((item) => item.id === planId)
  requireThat(p?.status === 'insufficient' && p.mode === 'recurring', '该计划无法恢复')
  requireThat((book.wallets.spot[p.from] || 0) >= p.quantity, '现货可用余额不足')
  p.status = 'active'
  p.due = now
}

export function cancelConversionPlan(book, planId) {
  const p = book.strategies.find((item) => item.id === planId)
  requireThat(p && ['active', 'insufficient'].includes(p.status), '该计划已结束')
  if (p.mode === 'limit') credit(book, 'spot', p.from, p.quantity)
  p.status = 'cancelled'
}
