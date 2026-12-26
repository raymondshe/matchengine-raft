import test from 'node:test'
import assert from 'node:assert/strict'
import { exitCommand, exitDraft, exitChartSamples, validExitPlan } from '../utils/positionExits.js'
import { entryTerms, entryAck, entryChartSamples } from '../utils/entryExits.js'
import { observedPercent, validProtection } from '../utils/exitProtection.js'

const rule = { bps: 500, revision: '7' }
const time = Date.UTC(2024, 1, 29, 23, 59, 59, 901)
const held = {
  leg: 'takeProfit',
  qualified: false,
  source: 'mark',
  markPrice: '106.00000001',
  markMs: time + 101,
  tradePrice: '100',
  tradeMs: time,
  fillSeq: '9007199254740993'
}
const passed = {
  ...held,
  qualified: true,
  source: 'contract',
  markPrice: '106.05',
  tradePrice: '101',
  tradeMs: time + 70000,
  markMs: time + 2800,
  fillSeq: '9007199254740995'
}
const lot = {
  id: 'paired',
  quantity: '2',
  side: 'long',
  valuation: { ownTriggered: false, pairedTriggered: false }
}
const info = {
  selected: lot,
  exitContract: lot.id,
  exitPlan: null,
  mark: { price: '101', fresh: true },
  exitPriceProtection: rule
}
const plan = {
  id: 'fixed',
  contract: lot.id,
  symbol: 'SOL',
  owner: 'trader',
  side: 'long',
  workingType: 'mark',
  quantity: null,
  state: 'armed',
  strategy: 'fixed',
  order: null,
  takeProfit: { trigger: '104', execution: 'market', price: null },
  stopLoss: null,
  observedPrice: null,
  createdMs: time - 5000,
  exitProtection: { ...rule, samples: [held, passed] }
}

test('仅显式勾选后提交锁定的规则，旧服务拒绝受保护的策略，修改原单需回传原版本', () => {
  const d = exitDraft(lot, null, 'mark')
  d.takeProfit.trigger = '104'
  assert.equal(exitCommand(d, info, 'SOL').priceProtect, undefined)
  d.priceProtect = true
  const req = exitCommand(d, info, 'SOL')
  assert.deepEqual([req.strategy, req.priceProtect, req.ruleRevision], ['protectedFixed', true, '7'])
  assert.throws(() => exitCommand(d, { ...info, exitPriceProtection: undefined }, 'SOL'), /待更新/)
  const edit = exitDraft(lot, plan, 'mark')
  assert.equal(edit.priceProtect, true)
  edit.priceProtect = false
  assert.equal(exitCommand(edit, { ...info, exitPlan: plan }, 'SOL').previousProtectionRevision, '7')
})
test('暂缓和放行都能切至各自行情源的真实分钟，完整保留毫秒、跨月日期和成交序号', () => {
  assert.equal(validExitPlan(plan), true)
  const points = exitChartSamples(plan)
  assert.equal(points.length, 4)
  assert.deepEqual(
    points.map((p) => p.point.source),
    ['venue-mark', 'venue-perp', 'venue-mark', 'venue-perp']
  )
  assert.ok(points.every(({ point }) => point.openTime === Math.floor(point.eventTime / 60000) * 60000))
  assert.equal(points[1].point.sampleSeq, held.fillSeq)
  assert.equal(points[3].point.eventTime, passed.tradeMs)
  assert.equal(points[0].point.eventTime, held.markMs)
  assert.equal(observedPercent(passed), '5%')
  const tampered = {
    ...plan,
    exitProtection: { ...rule, samples: [{ ...passed, tradePrice: '100.99999999' }] }
  }
  assert.equal(validExitPlan(tampered), false)
  assert.deepEqual(exitChartSamples(tampered), [])
  for (const patch of [
    { source: 'spot' },
    { markMs: 'wrong' },
    { tradePrice: '10e3' },
    { fillSeq: 1 },
    { leg: 'stopLoss' },
    { qualified: false }
  ]) {
    assert.equal(
      validProtection({ ...plan, exitProtection: { ...rule, samples: [{ ...passed, ...patch }] } }),
      false
    )
  }
})
test('开仓附带保护的授权、回执和复盘使用相同阈值及触发方向', () => {
  const order = { symbol: 'SOL', quantity: '1', side: 'buy', leverage: 3 }
  const entry = entryTerms(
    { source: 'mark', mode: 'price', takeProfit: '104', priceProtect: true },
    order,
    '100',
    rule
  )
  assert.equal(entry.ruleRevision, '7')
  const attached = {
    ...plan,
    id: 'opening',
    state: 'triggered',
    reference: '100',
    quantity: '1',
    takeProfit: '104',
    attempts: [],
    activation: null
  }
  assert.equal(
    entryAck({ ...order, entryExit: entry }, { id: 'opening', entryExit: attached }, 'trader'),
    true
  )
  assert.equal(entryChartSamples(attached).length, 4)
  assert.equal(
    entryAck(
      { ...order, entryExit: { ...entry, ruleRevision: '6' } },
      { id: 'opening', entryExit: attached },
      'trader'
    ),
    false
  )
  assert.equal(validProtection({ ...attached, side: 'short' }), false)
})
