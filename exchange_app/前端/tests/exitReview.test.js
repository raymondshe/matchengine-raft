import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import { validCloseTotals, validReview } from '../utils/closeSettlement.js'
import {
  reviewModel,
  reviewRows,
  reviewNote,
  reviewTitle,
  partialOrderLabel
} from '../../shared/security/exit-review.js'

const desk = reviewModel()
const order = '912c8a77-9a63-481c-b662-f446a9f5193a'
const plan = 'd655f75e-c064-46e3-911d-5099c124fcad'
const s = {
  asset: 'USDT',
  complete: true,
  count: '2',
  lastFill: '39',
  quantity: '0.6',
  averagePrice: '103.33333333',
  realizedPnl: '2',
  unlinked: '0',
  margin: '6',
  fee: '0.031',
  waived: '0',
  insurance: '0',
  walletChange: '7.969',
  exitReview: {
    plan,
    order,
    symbol: 'SOL',
    side: 'long',
    leg: 'takeProfit',
    carried: false,
    workingType: 'mark',
    observedMs: 1797171172000,
    entry: '100',
    trigger: '104.06',
    observed: '105',
    weightedAtoms: '620000000000000000',
    linePnl: '2.436',
    referenceEffect: '0.564',
    executionEffect: '-1',
    settlementEffect: '0',
    net: '1.969',
    bnbValue: '0',
    estimate: {
      quantity: '1',
      entry: '100',
      net: '4.00797',
      takerPpm: 500,
      feeAtFilled: '0.031218',
      netAtFilled: '2.404782',
      entryEffect: '0',
      feeEffect: '0.000218',
      difference: '-0.435782'
    }
  }
}
const r = s.exitReview
const p = {
  id: plan,
  order: { id: order },
  leg: r.leg,
  side: r.side,
  workingType: r.workingType,
  observedMs: r.observedMs,
  observedPrice: r.observed,
  takeProfit: { trigger: r.trigger },
  triggerEstimates: { takeProfit: r.estimate }
}
for (const [name, check] of [
  ['顾客端', validReview],
  ['工作台', desk]
]) {
  test(name + '部分成交按实际数量核对，不用已舍入均价或释放的保证金计算盈亏', () => {
    assert.ok(validCloseTotals(s, '0.6'))
    assert.equal(check(s, order, 'SOL', p), true)
    assert.equal(check(s, order, 'SOL'), true)
    assert.ok(!check(s, order, 'ETH', p))
    assert.ok(!check(s, plan, 'SOL'))
    assert.ok(!check(s, order, 'SOL', { ...p, side: 'short' }))
    assert.ok(
      !check(s, order, 'SOL', { ...p, triggerEstimates: { takeProfit: { ...r.estimate, quantity: '0.6' } } })
    )
    assert.ok(check({ ...s, exitReview: undefined }, order, 'SOL'))
    for (const patch of [
      { referenceEffect: '0' },
      { executionEffect: '1' },
      { trigger: '104.05' },
      { entry: '0' },
      { weightedAtoms: '619999990000000000' },
      { settlementEffect: '-0.01' },
      { net: '7.969' },
      { bnbValue: '0.1' },
      { leg: 'trailingStop' },
      { leg: '__proto__' },
      { side: 'buy' },
      { observed: '103' },
      { workingType: 'other' }
    ])
      assert.equal(
        check({ ...s, exitReview: { ...r, ...patch } }, order, 'SOL'),
        false,
        JSON.stringify(patch)
      )
    for (const patch of [
      { takerPpm: 499 },
      { netAtFilled: '4.00797' },
      { entryEffect: '1' },
      { quantity: '0.6' },
      { feeAtFilled: '0.031' },
      { net: '1.969' },
      { feeEffect: '-1' },
      { difference: '0' }
    ])
      assert.equal(
        check({ ...s, exitReview: { ...r, estimate: { ...r.estimate, ...patch } } }, order, 'SOL'),
        false
      )
    for (const patch of [
      { walletChange: '2' },
      { averagePrice: '103.33333334' },
      { quantity: '0' },
      { insurance: '1' },
      { complete: false },
      { asset: 'BTC' }
    ])
      assert.ok(!check({ ...s, ...patch }, order, 'SOL'))
  })
  test(name + '跟踪平空按价格方向计算，单列保险，BNB 折算不重复扣费', () => {
    const t = {
      ...s,
      quantity: '1',
      averagePrice: '96',
      margin: '10',
      realizedPnl: '3',
      insurance: '0.2',
      walletChange: '13.2',
      fee: '0',
      bnbFee: '0.0001',
      exitReview: {
        ...r,
        side: 'short',
        leg: 'trailingStop',
        workingType: 'contract',
        trigger: '94.5',
        observed: '95',
        weightedAtoms: '960000000000000000',
        linePnl: '5.5',
        referenceEffect: '-0.5',
        executionEffect: '-1',
        settlementEffect: '-1',
        bnbValue: '0.04',
        net: '3.16',
        estimate: undefined
      }
    }
    assert.ok(check(t, order, 'SOL'))
    assert.ok(!check({ ...t, exitReview: { ...t.exitReview, net: '3.2' } }, order, 'SOL'))
    assert.match(reviewNote(t), /每笔抵扣/)
    assert.match(reviewTitle(t.exitReview), /跟踪止损平空/)
  })
  test(name + '接续后按新开仓价计本段盈亏，原试算金额保持不变', () => {
    const t = {
      ...s,
      realizedPnl: '1.4',
      walletChange: '7.369',
      exitReview: {
        ...r,
        entry: '101',
        carried: true,
        linePnl: '1.836',
        net: '1.369',
        estimate: { ...r.estimate, entryEffect: '-0.6', difference: '-1.035782' }
      }
    }
    assert.ok(check(t, order, 'SOL', { ...p, coverage: { parent: 'previous' } }))
    assert.ok(!check(t, order, 'SOL', p))
    assert.ok(!check({ ...t, exitReview: { ...t.exitReview, carried: false } }, order, 'SOL'))
    assert.match(reviewNote(t), /本段/)
  })
}
test('精确金额校验不依赖运行环境的默认 Decimal 精度', () => {
  const model = reviewModel(Decimal.clone({ precision: 80 }))
  assert.equal(model(s, order, 'SOL'), desk(s, order, 'SOL'))
  assert.ok(reviewRows(s).some(([k, v]) => k === '按成交量试算' && v === '2.404782 USDT'))
  assert.match(reviewNote(s), /0.6 SOL/)
})
test('客服快照与当前订单按各自时点的已成交量和余量显示状态', () => {
  const order = { filled: '0.6', remaining: '0.4', state: 'cancelled' }
  assert.equal(partialOrderLabel(order), '部分成交，余量已撤')
  assert.equal(partialOrderLabel({ ...order, state: 'open' }), '部分成交，余量挂单中')
  assert.equal(partialOrderLabel({ ...order, state: 'expired' }), '部分成交，余量到期')
  assert.equal(partialOrderLabel({ ...order, filled: '0' }), '')
  assert.equal(partialOrderLabel({ ...order, remaining: '0' }), '')
})
