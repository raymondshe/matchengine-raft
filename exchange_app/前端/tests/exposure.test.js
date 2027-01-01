import { test } from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import { exposureBody, exposureInput, exposureLabel, exposureModel } from '../../shared/security/exposure.js'

const models = [exposureModel(Decimal.clone({ precision: 90 })), exposureModel()]
const token = 'aB_7-9.' + 'c'.repeat(64)
const time = 1797177965000
function sample(side = 'long', admin = false) {
  const long = side === 'long'
  const scenario = { kind: 'move', bps: -1000 }
  const q = exposureBody(
    scenario,
    { symbol: 'SOL', side, page: 0, filter: 'all' },
    token,
    admin ? 'client' : null
  )
  const live = { notional: '100', pnl: '0', maintenance: '0.5' }
  const trial = { notional: '90', pnl: long ? '-10' : '10', maintenance: '0.45' }
  const sums = {
    count: 1,
    unpriced: 0,
    margin: '10',
    live: { ...live, net: long ? '100' : '-100', warning: 0, critical: 0, paired: 0 },
    trial: { ...trial, net: long ? '90' : '-90', warning: 0, critical: long ? 1 : 0, paired: long ? 0 : 1 }
  }
  const common = {
    symbol: 'SOL',
    side,
    quantity: '1',
    entry: '100',
    margin: '10',
    locked: '0.2',
    available: '0.8'
  }
  const g = { ...common, ...sums, leverages: { 10: 1 }, mark: '100', markAt: time - 707, assumed: '90' }
  const item = {
    ...common,
    id: 'lot',
    created: 1797170000,
    leverage: 10,
    boundary: long ? '90.4522613' : '109.45273632',
    warningPrice: long ? '90.9090909' : '108.91089109',
    live: { ...live, price: '100', equity: '10', ratio: '5.00', level: 'normal', paired: false },
    trial: {
      ...trial,
      price: '90',
      equity: long ? '0' : '20',
      ratio: long ? null : '2.25',
      level: long ? 'critical' : 'normal',
      paired: !long
    }
  }
  const r = {
    actor: admin ? 'admin' : 'client',
    owner: 'client',
    scope: admin ? 'platform' : 'mine',
    restricted: false,
    asOfMs: time,
    serverMs: time + 1,
    validUntilMs: time + 60000,
    snapshot: token,
    scenario: { ...scenario },
    detail: { ...q.detail },
    total: structuredClone(sums),
    matches: 1,
    more: false,
    groups: [g],
    items: [item]
  }
  return { q, r, g, item, actor: r.actor }
}
function check({ q, r, actor }, ok = true) {
  for (const m of models) assert.equal(m.valid(r, q, actor), ok)
}
test('试算输入精度和正负变化范围', () => {
  assert.deepEqual(exposureInput('move', '-99.99'), { kind: 'move', bps: -9999 })
  assert.equal(exposureLabel(exposureInput('move', '+100')), '全部持仓 +100%')
  assert.equal(exposureInput('move', '-0.01').bps, -1)
  for (const s of ['-100', '100.01', '.01', '1e2', '0', '0.001', '+', '-0', '0x01'])
    assert.throws(() => exposureInput('move', s))
  assert.equal(exposureInput('price', '0000100.0100', 'ETH').price, '100.01')
  assert.equal(exposureInput('price', '1000000000', 'SOL').price, '1000000000')
  assert.equal(exposureInput('price', '0.00000001', 'BTC').price, '0.00000001')
  for (const v of ['1000000000.00000001', '-1', '0.000000001', '1e8', '0', '0.000'])
    assert.throws(() => exposureInput('price', v, 'SOL'))
  assert.throws(() => exposureInput('price', '10', 'XLAN'))
  assert.equal(exposureInput('current', '-1'), null)
})
test('逐仓多空对照、占用及触线筛选在工作台和 App 保持一致', () => {
  for (const admin of [true, false])
    for (const side of ['long', 'short']) {
      const s = sample(side, admin)
      check(s)
      for (const filter of ['locked', 'watch', 'paired', 'critical']) {
        s.r.detail.filter = s.q.detail.filter = filter
        check(s, filter === 'locked' || (side === 'short') === (filter === 'paired'))
      }
    }
})
test('拒绝错用户、越权范围、过期快照、跨条件和错页', () => {
  for (const change of [
    (s) => (s.r.owner = 'different'),
    (s) => (s.r.scope = 'mine'),
    (s) => (s.r.actor = 'different'),
    (s) => (s.r.snapshot = 'q.' + 'a'.repeat(64)),
    (s) => (s.r.serverMs = s.r.validUntilMs),
    (s) => s.r.validUntilMs++,
    (s) => s.r.scenario.bps--,
    (s) => (s.r.detail.side = 'short'),
    (s) => s.r.detail.page++,
    (s) => (s.r.more = true),
    (s) => (s.r.matches = 2),
    (s) => (s.item.buyer = '123'),
    (s) => (s.g.markAt -= 30000),
    (s) => (s.r.restricted = 0)
  ]) {
    const s = sample('long', true)
    change(s)
    check(s, false)
  }
})

test('拒绝错误的方向、杠杆、可平量、权益、金额或预警等级', () => {
  for (const change of [
    (s) => (s.g.entry = '100.001'),
    (s) => (s.g.locked = '0.4'),
    (s) => (s.g.live.net = '-100'),
    (s) => (s.item.leverage = 5),
    (s) => (s.item.live.equity = '0.1'),
    (s) => (s.item.trial.level = 'warning'),
    (s) => (s.item.trial.ratio = '0.00'),
    (s) => (s.item.live.ratio = '5.01'),
    (s) => (s.item.trial.pnl = '-11'),
    (s) => (s.g.assumed = '0.01'),
    (s) => (s.r.total.trial.pnl = '1'),
    (s) => (s.r.total.live.warning = 1),
    (s) => (s.item.live.notional = '99.99999999'),
    (s) => (s.r.total.trial.maintenance = '0.44'),
    (s) => (s.item.trial.paired = true),
    (s) => (s.g.mark = '1e2')
  ]) {
    const s = sample()
    change(s)
    check(s, false)
  }
})
test('对手触线时的浮盈上限与原始风险权益分别核对', () => {
  const s = sample('short')
  s.item.trial.pnl = s.g.trial.pnl = s.r.total.trial.pnl = '7'
  check(s)
  s.item.trial.pnl = s.g.trial.pnl = s.r.total.trial.pnl = '11'
  check(s, false)
})
test('缺价允许查看持仓但不展示估值，缺仓不能沿用上一次合计', () => {
  const s = sample()
  s.g.mark = s.g.markAt = s.g.assumed = null
  s.g.unpriced = s.r.total.unpriced = 1
  s.item.live = s.item.trial = s.g.live = s.g.trial = null
  check(s, false)
  s.r.total.live = s.r.total.trial = null
  check(s)
  s.r.items = []
  s.r.matches = 0
  s.r.groups = []
  s.r.detail = s.q.detail = null
  check(s, false)
  s.r.total = { count: 0, unpriced: 0, margin: '0', live: null, trial: null }
  check(s)
})
test('指定交易对标记价不改变其他币种，试算与当前快照可独立读取', () => {
  const s = sample()
  s.r.scenario = s.q.scenario = exposureInput('price', '1800', 'ETH')
  check(s, false)
  s.g.assumed = s.g.mark
  for (const row of [s.g, s.item, s.r.total]) row.trial = structuredClone(row.live)
  check(s)
  s.r.scenario = s.q.scenario = s.g.assumed = null
  for (const row of [s.g, s.item, s.r.total]) row.trial = null
  check(s)
})
