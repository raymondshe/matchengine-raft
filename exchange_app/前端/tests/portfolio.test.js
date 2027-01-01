import test from 'node:test'
import assert from 'node:assert/strict'
import { validPortfolio, validReserves, groups, formatValue, shareLabel, add } from '../utils/portfolio.js'
const t = 1797128000000,
  owner = 'private'
const position = { symbol: 'SOL', open: 1, unrealized: '2' }
const base = {
  wallet: 'spot',
  asset: 'USDT',
  free: '224',
  held: '76',
  explained: '76',
  locks: 1,
  excluded: false,
  unrealized: '0',
  principal: '0',
  interest: '0',
  gross: '300',
  debt: '0',
  net: '300'
}
const sample = {
  scope: 'mine',
  owner,
  actor: owner,
  asOfMs: t,
  serverMs: t + 1,
  through: '9007199254740993',
  details: true,
  reconciled: true,
  items: [
    base,
    {
      ...base,
      wallet: 'futures',
      free: '190.8',
      held: '59.2',
      explained: '59.2',
      locks: 2,
      gross: '250',
      unrealized: '2',
      net: '252'
    },
    {
      ...base,
      wallet: 'margin:ETH',
      asset: 'ETH',
      free: '0.01',
      held: '0.02',
      explained: '0.02',
      principal: '0.03',
      gross: '60',
      debt: '60',
      net: '0'
    },
    {
      ...base,
      wallet: 'funding',
      asset: 'XLAN',
      free: '1.004',
      held: '0',
      explained: '0',
      locks: 0,
      gross: null,
      net: null,
      excluded: true
    }
  ],
  quotes: [
    { venue: 'spot', symbol: 'ETH', price: '2000', observedMs: t - 1000, fresh: true },
    { venue: 'perp', symbol: 'SOL', price: '100', observedMs: t - 1200, fresh: true }
  ],
  validUntilMs: t + 88800,
  positions: [position],
  total: { gross: '610', unrealized: '2', debt: '60', net: '552' }
}
test('合约只叠加一次浮盈，逐仓扣除当前本息，XLAN 独立展示', () => {
  assert.ok(validPortfolio(sample, owner))
  const rows = groups(sample, 'asset')
  assert.deepEqual(
    rows.map((g) => [g.key, g.net]),
    [
      ['USDT', '552'],
      ['ETH', '0'],
      ['XLAN', null]
    ]
  )
  assert.equal(rows.at(-1).excluded, true)
  assert.equal(rows.at(-1).small, false)
  assert.equal(shareLabel(rows[0].ratio), '90.16%')
  assert.equal(groups(sample, 'wallet').find((x) => x.key === 'futures').net, '252')
})
test('账户切换、重复钱包、多余报价、伪造总计或虚假对账状态均拒绝', () => {
  assert.equal(validPortfolio(sample, 'other'), false)
  for (const mutate of [
    (r) => (r.actor = 'other'),
    (r) => (r.scope = 'platform'),
    (r) => r.items.push(base),
    (r) => (r.items[0].wallet = 'unlisted'),
    (r) => (r.items[1].unrealized = '4'),
    (r) => (r.total.net = '550'),
    (r) => (r.items[0].explained = '70'),
    (r) => r.quotes.push({ ...r.quotes[0], symbol: 'BTC' }),
    (r) => (r.items[3].excluded = false),
    (r) => (r.items[2].interest = '0.001'),
    (r) => r.positions.push(position)
  ]) {
    const r = structuredClone(sample)
    mutate(r)
    assert.equal(validPortfolio(r, owner), false)
  }
  const broken = structuredClone(sample)
  broken.items[0].explained = '71'
  broken.reconciled = false
  assert.ok(validPortfolio(broken, owner))
})
test('单一币种缺价时保留原币余额，不能用零填充估值', () => {
  const r = structuredClone(sample)
  Object.assign(r.quotes[0], { fresh: false, observedMs: null, price: null })
  Object.assign(r.items[2], { gross: null, debt: null, net: null })
  Object.assign(r.total, { gross: null, debt: null, net: null })
  assert.ok(validPortfolio(r, owner))
  assert.equal(groups(r, 'asset')[0].ratio, null)
  r.items[2].net = '0'
  assert.equal(validPortfolio(r, owner), false)
})
test('失效的合约标记价只影响对应浮盈和净资产', () => {
  const r = structuredClone(sample)
  Object.assign(r.quotes[1], { observedMs: t - 90000, fresh: false })
  r.validUntilMs = t + 89000
  r.positions[0].unrealized = null
  r.items[1].unrealized = r.items[1].net = r.total.net = r.total.unrealized = null
  assert.ok(validPortfolio(r, owner))
  assert.equal(groups(r, 'wallet').find((x) => x.key === 'spot').net, '300')
  r.quotes[1].fresh = true
  assert.equal(validPortfolio(r, owner), false)
})
test('只隐藏无负债无冻结的小额资产，负值不丢失', () => {
  for (const [patch, small] of [
    [{}, true],
    [{ held: '0.01' }, false],
    [{ interest: '0.00000001' }, false],
    [{ net: '-1' }, false],
    [{ gross: '1' }, false]
  ]) {
    const row = { ...base, gross: '0.05', net: '0.05', held: '0', explained: '0', ...patch }
    assert.equal(groups({ ...sample, items: [row] }, 'asset')[0].small, small)
  }
})
test('超过 JS 安全整数的金额精确累加，极小额不显示为零', () => {
  assert.equal(add('90071992547.40992001', '1.00000001'), '90071992548.40992002')
  assert.equal(formatValue('1234567.995'), '1,234,568.00')
  assert.equal(formatValue('0.00000001'), '<0.01')
  assert.equal(formatValue('-0.001'), '−<0.01')
  assert.equal(formatValue(null), '—')
})
test('首页轻量响应不伪造冻结核对结果', () => {
  const r = structuredClone(sample)
  r.details = false
  r.reconciled = null
  for (const item of r.items) {
    item.locks = null
    item.explained = null
  }
  assert.ok(validPortfolio(r, owner, false))
  assert.ok(!validPortfolio(r, owner, true))
})
test('逐笔冻结页核对账户、来源、页码、金额与操作编号', () => {
  const row = {
    id: 'order:one',
    source: 'order',
    reference: 'one',
    asset: 'USDT',
    wallet: 'spot',
    created: t / 1000,
    side: 'buy',
    symbol: 'ETH',
    amount: '76',
    state: 'reserved'
  }
  const data = {
    actor: owner,
    owner,
    scope: 'mine',
    serverMs: t,
    asset: 'USDT',
    wallet: 'spot',
    held: '76',
    explained: '76',
    items: [row],
    offset: 0,
    next: null,
    count: 1
  }
  assert.ok(validReserves(data, owner, base))
  for (const changes of [
    { actor: 'other' },
    { wallet: 'funding' },
    { explained: '72' },
    { next: '20.bad' },
    { items: [{ ...row, reference: 'two' }] },
    { items: [row, row], count: 2, explained: '152' }
  ]) {
    assert.equal(validReserves({ ...data, ...changes }, owner, base), false)
  }
  assert.ok(
    validReserves(
      { ...data, held: '80', explained: '80', next: '1.' + 'a'.repeat(64), count: 2 },
      owner,
      base,
      0,
      1
    )
  )
})
