import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import {
  holdingLevels,
  holdingModel,
  validHoldingLevels,
  validHoldingRule,
  holdingName
} from '../../shared/security/xlan-holding.js'
import {
  validControls,
  validBudgetProof,
  previewInput,
  checkProjection,
  ruleDraft,
  previewRules,
  uniform,
  sameRules,
  validChanges
} from '../utils/xlanRules.js'

const t = 86400000 * 20000 - 28800000
const rule = {
  mode: 'auto',
  scopes: { spot: 'auto', margin: 'auto', perp: 'auto' },
  revision: '25',
  reserve: '0',
  dailyLimit: null,
  holdingRule: 'follow'
}
const holding = {
  rule: 'follow',
  floor: '0.05',
  locked: '0.02',
  free: '0.04',
  reserve: '0',
  keepFree: '0.03'
}
const budget = { holding, spendable: '0.01', remaining: null, used: '0', serverMs: t - 1, resetMs: t }
const record = { ...rule, createdMs: t - 2500, afterFill: '1' }
const p = {
  ...rule,
  holdingLevels,
  available: '0.04',
  locked: '0.02',
  total: '0.06',
  spent: '0',
  budget,
  changes: { items: [record], next: null }
}
const row = { paid: '0.0001', refund: '0.000005', delta: '-0.01', limitedBy: 'holding', state: 'spent' }
const receipt = {
  ...row,
  rate: '2000',
  rulesRevision: '25',
  balanceAfter: '0.05',
  mode: 'auto',
  budget: {
    holding,
    freeBefore: '0.04',
    reserve: '0',
    usedBefore: '0',
    usedAfter: '0.01',
    spendable: '0.01',
    dailyLimit: null
  }
}
for (const [client, model] of [
  ['工作台', holdingModel()],
  ['App', holdingModel(Decimal.clone({ precision: 60 }))]
]) {
  test(client + '按总持有量选择档位，跨八位小数和大整数边界时不丢精度', () => {
    for (const [i, value] of holdingLevels.entries()) {
      assert.equal(model.plan('follow', value, '0', '0').floor, value)
      assert.equal(
        model.plan('follow', new Decimal(value).minus('0.00000001').toFixed(), '0', '0').floor,
        holdingLevels[i - 1] ?? '0'
      )
      assert.equal(model.plan('vip' + (i + 1), '0', '0', '0').floor, value)
    }
    assert.deepEqual(model.plan('follow', '0.04', '0.02', '0'), holding)
    assert.equal(model.plan('follow', '0.00000001', '99999999.99999999', '0').keepFree, '0')
    assert.equal(
      model.plan('vip5', '99999999.99999999', '0', '99999999.99999998').keepFree,
      '99999999.99999998'
    )
    assert.throws(() => model.plan('vip1', '99999999.99999999', '0.00000002', '0'))
    assert.equal(model.plan('vip5', '100000000', '0', '100000000').keepFree, '100000000')
    assert.equal(model.plan('vip5', '100000000', '0', '0').keepFree, '250')
  })
  test(client + '固定档位超过余额和手动保留额时仍能解释零抵扣', () => {
    const h = model.plan('vip2', '0.04', '0.02', '0.08')
    assert.equal(h.keepFree, '0.04')
    assert.equal(model.valid(h, h.rule, h.free, h.locked, h.reserve, null, '0', 'holding'), true)
    assert.equal(model.valid(h, h.rule, h.free, h.locked, h.reserve, null, '0', 'reserve'), false)
    const x = {
      ...receipt,
      state: 'earned',
      delta: '0.01',
      balanceAfter: '0.07',
      refund: '0',
      budget: { ...receipt.budget, holding: h, reserve: h.reserve, spendable: '0', usedAfter: '0' }
    }
    assert.ok(model.receipt(x))
    assert.ok(validBudgetProof(x))
    assert.equal(model.receipt({ ...x, limitedBy: null }), false)
    assert.equal(model.receipt({ ...receipt, refund: '0.00000499' }), false)
    assert.equal(model.receipt({ ...receipt, limitedBy: null }), false)
    assert.ok(
      model.discount(
        { paid: '0.00000005', refund: '0.00000001', state: 'spent', delta: '-0.00000002', limitedBy: null },
        '0.04',
        'auto',
        '1.00000001'
      )
    )
    assert.ok(
      model.discount(
        { paid: '1', refund: '0', state: 'bnb', delta: '0', limitedBy: null },
        '0.04',
        'auto',
        '0'
      )
    )
  })
  test(client + '拒绝篡改门槛、结算前后持仓、保留值、当日上限或限额原因', () => {
    assert.ok(model.receipt(receipt))
    for (const patch of [
      { locked: '0.01' },
      { floor: '0' },
      { free: '0.05' },
      { rule: 'vip2' },
      { keepFree: '0.02999999' },
      { reserve: '0.001' },
      { rule: 'off' }
    ]) {
      const r = { ...receipt, budget: { ...receipt.budget, holding: { ...holding, ...patch } } }
      assert.equal(model.receipt(r), false)
      assert.equal(validBudgetProof(r), false)
    }
    for (const patch of [
      { limitedBy: 'balance' },
      { balanceAfter: '0.04' },
      { delta: '-0.02' },
      { budget: { ...receipt.budget, dailyLimit: '0.009' } },
      { budget: { ...receipt.budget, holding: null } }
    ]) {
      assert.equal(model.receipt({ ...receipt, ...patch }), false)
      assert.equal(validBudgetProof({ ...receipt, ...patch }), false)
    }
  })
}
test('个人设置与限额试算优先执行最严格的限制，未升级的服务保留旧请求格式', () => {
  assert.ok(validControls(p))
  assert.ok(validBudgetProof(receipt))
  assert.ok(validChanges(p.changes))
  assert.equal(uniform(p), false)
  assert.equal(sameRules(p, { ...p, holdingRule: 'off' }), false)
  const d = ruleDraft(p)
  assert.ok(!previewRules(p, d).changed)
  assert.equal(previewRules(p, d).amount, '0.01')
  d.holdingRule = 'vip2'
  assert.equal(previewRules(p, d).amount, '0')
  d.holdingRule = 'vip1'
  d.reserve = '.032'
  assert.equal(previewRules(p, d).amount, '0.008')
  d.dailyLimit = '.001'
  assert.equal(previewRules(p, d).amount, '0.001')
  d.holdingRule = 'off'
  assert.equal(previewRules(p, d).body.holdingRule, 'off')
  const legacy = { ...p }
  delete legacy.holdingRule
  delete legacy.holdingLevels
  assert.ok(!('holdingRule' in previewRules(legacy, d).body))
  assert.ok(previewRules(legacy, { ...d, holdingRule: 'follow' }).error)
})
test('账户摘要只接受匹配的持币规则、锁仓和经核对的版本', () => {
  assert.equal(holdingName('vip3'), '固定 5 XLAN')
  assert.ok(!validHoldingRule('vip6'))
  assert.ok(!validHoldingLevels(['0.05']))
  for (const v of [
    { locked: '0.01999999' },
    { holdingRule: 'vip1' },
    { holdingLevels: ['0'] },
    { holdingRule: null },
    { holdingRule: 'bad' },
    { budget: { ...budget, holding: null } },
    { budget: { ...budget, spendable: '0.04' } }
  ])
    assert.equal(validControls({ ...p, ...v }), false)
})
test('下单试算只显示与当前偏好、预算以及挂单和吃单返还相符的金额', () => {
  const profile = { user: { id: 'u' }, xlanPreference: rule, bnbFeePreference: { enabled: false } }
  const review = {
    owner: 'u',
    body: { symbol: 'ETH', venue: 'spot', type: 'market', side: 'buy' },
    fees: { asset: 'ETH', taker: '0.0001' }
  }
  const ctx = previewInput(review, profile)
  const q = {
    market: 'spot',
    symbol: 'ETH',
    side: 'buy',
    mode: 'auto',
    asset: 'ETH',
    owner: 'u',
    revision: '25',
    rate: '2000',
    observedMs: t - 500,
    bnb: false,
    serverMs: t - 1,
    resetMs: t,
    dailyRemaining: null,
    holding,
    spendable: '0.01',
    maker: null,
    taker: row
  }
  assert.equal(checkProjection(ctx, q).length, 1)
  for (const patch of [
    { holding: null },
    { holding: { ...holding, rule: 'vip1' } },
    { dailyRemaining: '0.009' },
    { holding: { ...holding, floor: '0.5' } },
    { taker: { ...row, limitedBy: 'daily' } }
  ])
    assert.equal(checkProjection(ctx, { ...q, ...patch }), null)
  assert.equal(checkProjection({ ...ctx, holdingRule: 'vip2' }, q), null)
})
