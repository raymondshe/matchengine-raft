import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import { basisModel, basisQuery, basisSigned } from '../../shared/security/spot-basis.js'
import { repaymentAnchor, matchesRepayment } from '../utils/walletJournal.js'
const id = '7fd9fce2-3f24-4e39-a01c-b90bee73c111'
const q = { owner: 'customer', actor: 'customer', scope: 'mine', asset: 'ETH', view: 'sales' }
const t = 1797174193
const summary = {
  free: '0.01',
  held: '0.01',
  total: '0.02',
  known: '0.02',
  unknown: '0',
  lots: 1,
  cost: '40',
  average: '2000',
  price: '2100',
  priceAt: t * 1000,
  value: '42',
  floating: '2',
  sold: '0.04',
  priced: '0.02',
  sales: 1,
  saleCost: '40',
  proceeds: '41',
  realized: '1',
  unpriced: '0.02',
  unpricedProceeds: '41',
  expense: '0'
}
const sale = {
  seq: '9007199254740999',
  created: t,
  kind: 'sell',
  reason: '卖出成交交割',
  quantity: '0.04',
  known: '0.02',
  cost: '40',
  cash: '82.1',
  fee: '0.1',
  bnb: '0',
  bnbValue: '0',
  net: '82',
  proceeds: '41',
  realized: '1',
  sources: 3,
  order: id,
  fill: '9',
  swap: null
}
const initial = {
  ...q,
  count: 1,
  event: null,
  next: null,
  through: sale.seq,
  asOfMs: t * 1000 + 20,
  summary,
  items: [sale],
  target: null
}
function verify(d, v = initial, expected = q, pass = true) {
  assert.equal(basisModel(d).valid(v, expected), pass)
}
const refusal = (D, fn) => {
  const v = structuredClone(initial)
  fn(v)
  verify(D, v, q, false)
}
for (const d of [Decimal.clone({ precision: 90 }), null]) {
  const prefix = d ? '顾客端' : '管理端'
  test(prefix + '按已知数量分摊净收入，拒绝把未知数量算成利润', () => {
    verify(d)
    for (const f of [
      (v) => (v.summary.floating = '2.1'),
      (v) => (v.summary.average = '1999'),
      (v) => (v.summary.realized = '41'),
      (v) => (v.summary.free = '0.02'),
      (v) => (v.summary.unknown = '0.02'),
      (v) => (v.items[0].net = '82.1'),
      (v) => (v.items[0].proceeds = '82'),
      (v) => (v.items[0].sources = 0),
      (v) => (v.items[0].cost = null),
      (v) => (v.items[0].kind = 'buy'),
      (v) => (v.items[0].fee = '0.000000001'),
      (v) => (v.summary.cost = 40),
      (v) => (v.summary.sold = '2e-2')
    ])
      refusal(d, f)
    verify(d, { ...initial, summary: { ...summary, expense: '0.01', realized: '0.99' } })
  })
  test(prefix + '缺价保留成本并拒绝过时报价和跨账户回执', () => {
    verify(d, {
      ...initial,
      summary: { ...summary, price: null, priceAt: null, value: null, floating: null }
    })
    for (const f of [
      (v) => (v.summary.priceAt -= 90001),
      (v) => (v.summary.priceAt += 100),
      (v) => (v.actor = 'desk'),
      (v) => (v.owner = 'other'),
      (v) => (v.scope = 'platform'),
      (v) => (v.asset = 'BTC'),
      (v) => (v.through = '9007199254740998'),
      (v) => (v.items[0].fill = null),
      (v) => (v.next = 'bad')
    ])
      refusal(d, f)
    const admin = { ...q, actor: 'admin', scope: 'platform' }
    verify(d, { ...initial, ...admin }, admin)
  })
  test(prefix + '逐笔复核消耗的多个批次及其剩余量，流水号超过安全整数时仍保持顺序', () => {
    const params = { ...q, event: sale.seq, view: 'sources' }
    const lot = {
      seq: '9007199254740998',
      created: t,
      reason: '买入成交交割',
      quantity: '0.01',
      cost: '20',
      initial: '0.03',
      initialCost: '60'
    }
    const parts = [
      lot,
      {
        ...lot,
        seq: '9007199254740997',
        quantity: '0.02',
        cost: null,
        initialCost: null,
        reason: '账户划入'
      },
      { ...lot, seq: '6' }
    ]
    const s = { ...initial, ...params, target: sale, count: 3, items: parts }
    verify(d, s, params)
    verify(d, { ...s, items: [lot, lot, parts[2]] }, params, false)
    verify(d, { ...s, target: { ...sale, seq: '7' } }, params, false)
    verify(d, { ...s, items: [lot, parts[1], { ...parts[2], cost: '21' }] }, params, false)
    verify(d, { ...s, items: [lot, parts[1], { ...parts[2], quantity: '0.04' }] }, params, false)
  })
  test(prefix + '另付 BNB 和手续费扣完整笔买入分别核算', () => {
    const buy = {
      ...sale,
      kind: 'buy',
      reason: '买入成交交割',
      fee: '0',
      cash: '200',
      quantity: '0.1',
      known: '0.1',
      bnb: '0.000375',
      bnbValue: '0.15',
      cost: '200.15',
      net: '200.15',
      sources: 0,
      proceeds: null,
      realized: null
    }
    const expense = {
      ...buy,
      seq: '18',
      kind: 'expense',
      cash: '200',
      fee: '0.1',
      net: '200',
      known: '0',
      quantity: '0',
      cost: null,
      bnb: '0',
      bnbValue: '0',
      realized: '-200'
    }
    const params = { ...q, view: 'history' }
    const valid = { ...initial, ...params, items: [buy, expense], count: 2 }
    verify(d, valid, params)
    verify(d, { ...valid, items: [{ ...buy, fee: '0.0001' }, expense] }, params, false)
    verify(d, { ...valid, items: [buy, { ...expense, realized: '0' }] }, params, false)
  })
}
test('成本入口只定位到指定币种的现货流水', () => {
  const a = repaymentAnchor(sale.seq, 'basis-' + sale.seq, 'spot', 'ETH')
  assert.equal(a.before, '9007199254741000')
  assert.ok(a.basis)
  const m = { seq: sale.seq, wallet: 'spot', asset: 'ETH' }
  assert.ok(matchesRepayment({ items: [m] }, a))
  for (const patch of [{ wallet: 'funding' }, { asset: 'BTC' }, { seq: '10' }])
    assert.ok(!matchesRepayment({ items: [{ ...m, ...patch }] }, a))
  assert.equal(repaymentAnchor(sale.seq, 'basis-' + sale.seq, 'spot', 'USDT'), null)
  assert.equal(repaymentAnchor(sale.seq, 'basis-' + sale.seq, 'margin:ETH', 'ETH'), null)
  assert.equal(basisQuery(q), '/wallets/spot-basis?asset=ETH&view=sales')
  assert.equal(basisSigned(null), '—')
})

const root = {
  seq: '6',
  created: t,
  wallet: 'spot',
  cost: '120',
  reason: '买入成交交割',
  quantity: '0.06',
  offset: '0.01',
  hops: 3
}
const portion = {
  rank: '7001',
  seq: '26',
  origin: root,
  created: t,
  reason: '账户划入',
  initial: '0.03',
  initialCost: '60',
  usedBefore: '0',
  quantity: '0.03',
  cost: '60'
}
const credit = {
  ...sale,
  seq: '26',
  kind: 'in',
  quantity: '0.05',
  known: '0.03',
  cost: '60',
  reason: '账户划入',
  carry: { from: 'margin:ETH', debit: '25', reference: id, lots: 2 },
  cash: null,
  order: null,
  fill: null,
  net: null,
  proceeds: null,
  fee: '0',
  realized: null,
  sources: 0
}
const unknown = {
  ...portion,
  rank: '7000',
  origin: { ...root, seq: '2', reason: '链上充值确认', wallet: 'funding', cost: null },
  initial: '0.02',
  quantity: '0.02',
  cost: null,
  initialCost: null
}
const hop = (n, from, to, quantity = '0.05') => ({
  seq: String(n),
  debit: String(n - 1),
  from,
  to,
  reason: '账户划入',
  created: t,
  quantity,
  reference: id
})
for (const d of [Decimal.clone({ precision: 90 }), null]) {
  const name = d ? '顾客端' : '管理端'
  const received = { ...q, view: 'received', event: '26' }
  const got = {
    ...initial,
    ...received,
    method: 'fifo-carry-v2',
    target: credit,
    count: 2,
    items: [portion, unknown]
  }
  const pathQ = { ...q, view: 'path', event: portion.rank }
  const chain = {
    ...initial,
    ...pathQ,
    method: 'fifo-carry-v2',
    target: portion,
    count: 3,
    items: [hop(26, 'margin:ETH', 'spot'), hop(22, 'funding', 'margin:ETH'), hop(15, 'spot', 'funding')]
  }
  function rejects(response, args, changes) {
    for (const edit of changes) {
      const next = structuredClone(response)
      edit(next)
      verify(d, next, args, false)
    }
  }
  test(name + '同一划入号分开核算已知与未知成本批次，核对原始分摊范围', () => {
    verify(d, got, received)
    rejects(got, received, [
      (r) => (r.items[0].rank = '7000'),
      (r) => (r.items[0].origin.offset = '0.04'),
      (r) => (r.items[0].usedBefore = '0.01'),
      (r) => (r.items[0].origin.cost = '121'),
      (r) => (r.items[0].origin.wallet = 'margin:BTC'),
      (r) => (r.items[1].seq = '25'),
      (r) => (r.items[1].cost = '0'),
      (r) => (r.target.known = '0.04'),
      (r) => (r.target.carry.debit = '27'),
      (r) => (r.target.carry.lots = 3),
      (r) => (r.target.carry.from = 'spot')
    ])
  })
  test(name + '按原始入账位置复算已消耗部分并保留最后一位成本', () => {
    const args = { ...q, view: 'lots' }
    const v = {
      ...initial,
      ...args,
      method: 'fifo-carry-v2',
      items: [{ ...portion, quantity: '0.02', usedBefore: '0.01', cost: '40' }]
    }
    verify(d, v, args)
    rejects(v, args, [
      (r) => (r.items[0].usedBefore = '0.00999999'),
      (r) => (r.items[0].cost = '39.99999999'),
      (r) => (r.items[0].origin = null)
    ])
  })
  test(name + '路径须按顺序衔接原始入账、划出和划入账户', () => {
    verify(d, chain, { ...pathQ, match: portion })
    rejects(chain, pathQ, [
      (r) => (r.items[1].from = 'spot'),
      (r) => (r.items[1].debit = '10'),
      (r) => (r.items[2].from = 'earn'),
      (r) => (r.items[0].seq = '25'),
      (r) => (r.items[1].quantity = '0.001'),
      (r) => (r.items[1].reference = '?'),
      (r) => (r.target.origin.hops = 4),
      (r) => (r.target.origin.seq = '15'),
      (r) => (r.target.rank = '7000'),
      (r) => (r.target.origin.wallet = 'funding')
    ])
    verify(d, chain, { ...pathQ, match: unknown }, false)
  })
}
test('从路径只打开本账户对应钱包和币种的一笔关联流水', () => {
  for (const w of ['spot', 'funding', 'margin:ETH', 'earn', 'withdrawal']) {
    const p = repaymentAnchor('556', 'route-556', w, 'ETH')
    assert.ok(p.basis)
    assert.equal(p.before, '557')
    assert.ok(matchesRepayment({ items: [{ seq: '556', wallet: w, asset: 'ETH' }] }, p))
  }
  assert.ok(repaymentAnchor('7', 'route-7', 'futures', 'BNB'))
  for (const w of ['futures', 'margin:SOL', 'earn_budget', 'other'])
    assert.equal(repaymentAnchor('556', 'route-556', w, 'ETH'), null)
})
