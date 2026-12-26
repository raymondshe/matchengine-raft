import test from 'node:test'
import assert from 'node:assert/strict'
import {
  spendable,
  sameRules,
  uniform,
  previewRules,
  ruleDraft,
  validChanges,
  validControls,
  validBudgetProof,
  previewInput,
  checkProjection,
  xlanMarketMode
} from '../utils/xlanRules.js'
const t = 86400000 * 20000 - 28800000
const rule = {
  mode: 'auto',
  scopes: { spot: 'auto', margin: 'earn', perp: 'off' },
  revision: '100',
  reserve: '0.001',
  dailyLimit: '0.002'
}
const record = { ...rule, createdMs: t - 2345, afterFill: '22' }
const budget = {
  used: '0.00199999',
  remaining: '0.00000001',
  spendable: '0.00000001',
  serverMs: t - 1,
  resetMs: t
}
const p = { ...rule, available: '0.005', spent: '1', budget, changes: { items: [record], next: null } }
const proof = {
  rulesRevision: '100',
  mode: 'auto',
  rate: '1',
  delta: '-0.00000001',
  balanceAfter: '0.00499999',
  limitedBy: 'daily',
  budget: {
    reserve: '0.001',
    dailyLimit: '0.002',
    usedBefore: '0.00199999',
    usedAfter: '0.002',
    spendable: '0.00000001',
    freeBefore: '0.005'
  }
}
test('逐仓、永续与现货使用各自设置，旧版沿用统一模式', () => {
  assert.equal(uniform(p), false)
  assert.equal(xlanMarketMode(p, 'margin:ETH', 'spot'), 'earn')
  assert.equal(xlanMarketMode(p, 'futures', 'perp'), 'off')
  assert.equal(xlanMarketMode(p, 'spot', 'spot'), 'auto')
  assert.equal(xlanMarketMode({ mode: 'off' }, 'margin', 'spot'), 'off')
  assert.equal(uniform({ mode: 'earn' }), true)
  assert.equal(sameRules(rule, record), true)
})
test('按精确小数计算剩余、保留和固定八位边界', () => {
  assert.equal(validControls(p), true)
  const d = ruleDraft(p)
  assert.equal(previewRules(p, d).amount, '0.00000001')
  assert.equal(previewRules(p, d).changed, false)
  d.reserve = '.00499999'
  d.dailyLimit = ''
  assert.equal(previewRules(p, d).amount, '0.00000001')
  assert.equal(previewRules(p, d).changed, true)
  d.reserve = '0.06'
  assert.equal(previewRules(p, d).amount, '0')
  assert.equal(previewRules(p, d).body.dailyLimit, null)
  d.scopes.spot = 'off'
  assert.equal(p.scopes.spot, 'auto')
  for (const s of ['0', '-1', '1e2', '.1.1', '1.', '100000000.00000001', '0.000000001', ' 1', '-0', '0.00'])
    assert.ok(previewRules(p, { ...d, dailyLimit: s }).error)
})
test('拒绝不一致的额度、跨日时间和历史版本', () => {
  for (const patch of [
    { resetMs: t + 1 },
    { serverMs: t },
    { used: '1.1' },
    { remaining: null },
    { used: '0.00001' },
    { spendable: '0.00000002' }
  ])
    assert.equal(validControls({ ...p, budget: { ...budget, ...patch } }), false)
  for (const patch of [
    { revision: '101' },
    { scopes: { ...rule.scopes, margin: 'all' } },
    { spent: '0' },
    { changes: null },
    { reserve: '1e-4' }
  ])
    assert.equal(validControls({ ...p, ...patch }), false)
  assert.equal(validChanges({ items: [record, record], next: null }), false)
  assert.equal(validChanges(p.changes, '100'), false)
  assert.equal(validChanges(p.changes, '101'), true)
})
test('核对逐笔凭证的可用数、每日累计变化和保留额', () => {
  assert.ok(validBudgetProof(proof))
  for (const patch of [
    { usedAfter: '0.003' },
    { freeBefore: '0.008' },
    { dailyLimit: '0.00199999' },
    { spendable: '1' },
    { reserve: '0.005' }
  ])
    assert.equal(validBudgetProof({ ...proof, budget: { ...proof.budget, ...patch } }), false)
  assert.equal(validBudgetProof({ ...proof, rulesRevision: '0' }), false)
  assert.equal(validBudgetProof({ ...proof, budget: null }), false)
})
const profile = {
  user: { id: 'a' },
  xlanPreference: p,
  bnbFeePreference: { enabled: false, futures: { enabled: false } }
}
const trade = {
  owner: 'a',
  fees: { asset: 'ETH', maker: '0.00005', taker: '0.0001' },
  body: { venue: 'spot', symbol: 'ETH', type: 'limit', side: 'buy' }
}
const context = previewInput(trade, profile)
const row = { state: 'spent', refund: '0.000001', delta: '-0.002', limitedBy: 'daily' }
const reply = {
  mode: 'auto',
  owner: 'a',
  market: 'spot',
  side: 'buy',
  symbol: 'ETH',
  asset: 'ETH',
  revision: '100',
  bnb: false,
  serverMs: t - 10,
  resetMs: t,
  rate: '2000',
  observedMs: t - 1000,
  spendable: '0.002',
  maker: { ...row, paid: '0.00005' },
  taker: { ...row, paid: '0.0001' }
}
test('下单试算不跨账户或市场，隐藏 BNB、条件单或关闭市场的金额', () => {
  assert.equal(previewInput(trade, { ...profile, user: { id: 'b' } }), null)
  assert.equal(previewInput(trade, { ...profile, bnbFeePreference: { enabled: true } }), null)
  assert.equal(previewInput({ ...trade, body: { ...trade.body, venue: 'perp' } }, profile), null)
  assert.equal(previewInput({ ...trade, condition: {} }, profile).input, undefined)
  assert.equal(
    previewInput({ ...trade, body: { ...trade.body, timeInForce: 'IOC' } }, profile).input.maker,
    '0'
  )
  const exit = {
    owner: 'a',
    trade: { side: 'buy', fee: '0.01' },
    request: { symbol: 'ETH' },
    xlan: p,
    bnb: { enabled: false }
  }
  assert.equal(previewInput(exit, profile).mode, 'earn')
  assert.equal(previewInput(exit, profile).input.maker, '0')
})
test('按返还原币方向和精度校验试算，拒绝过期行情和越额', () => {
  assert.equal(checkProjection(context, reply).length, 2)
  for (const patch of [
    { owner: 'b' },
    { market: 'perp' },
    { side: 'sell' },
    { bnb: true },
    { revision: '99' },
    { observedMs: t - 90099 },
    { rate: '0' },
    { spendable: '0.00199999' },
    { maker: null }
  ])
    assert.equal(checkProjection(context, { ...reply, ...patch }), null)
  for (const patch of [
    { delta: '-0.00200001' },
    { refund: '0.00001' },
    { state: 'earned' },
    { paid: '0.0002' }
  ])
    assert.equal(checkProjection(context, { ...reply, taker: { ...reply.taker, ...patch } }), null)
})
test('随机八位余额和极端费率与整数计算一致，奖励不超过剩余发行量', () => {
  let seed = 1209001n
  const next = () => (seed = (seed * 25214903917n + 11n) % 9223372036854775783n)
  const U = 100000000n,
    C = U * U
  const str = (n) =>
    n < 0n
      ? '-' + str(-n)
      : String(n / U) +
        (n % U
          ? '.' +
            String(n % U)
              .padStart(8, '0')
              .replace(/0+$/, '')
          : '')
  const min = (a, b) => (a < b ? a : b)
  let burnCount = 0,
    capCount = 0
  for (let i = 0; i < 10000; ++i) {
    const usage = next() % (C - 1n),
      free = next() % (C - usage),
      reserve = next() % C,
      cap = (next() % C) + 1n
    const allowed = min(free - reserve, i % 2 === 0 ? free : cap - usage)
    const raw = allowed < 0n ? 0n : allowed
    const dailyLimit = i % 2 === 0 ? null : str(cap)
    assert.equal(spendable(str(free), str(reserve), dailyLimit, str(usage)), str(raw))
    const rate = (next() % (500000n * U)) + 1n
    const paid = (next() % (20000n * U)) + 1n
    const refund = min(paid / 5n, (raw * U) / rate)
    const burn = (refund * rate + U - 1n) / U
    const credit = burn === 0n ? min(C - free - usage, (paid * rate) / (20n * U)) : 0n
    const delta = credit - burn
    if (burn) burnCount++
    if (credit && credit === C - free - usage) capCount++
    const p = { ...context, input: { ...context.input, maker: str(paid), taker: '0' } }
    const row = {
      state: burn ? 'spent' : credit ? 'earned' : 'dust',
      delta: str(delta),
      paid: str(paid),
      refund: str(refund),
      limitedBy: null
    }
    const q = { ...reply, maker: row, taker: null, rate: str(rate), spendable: str(raw) }
    assert.ok(checkProjection(p, q), 'preview ' + i)
    assert.ok(
      validBudgetProof({
        ...row,
        mode: 'auto',
        rate: str(rate),
        rulesRevision: '1',
        balanceAfter: str(free + delta),
        budget: {
          reserve: str(reserve),
          freeBefore: str(free),
          dailyLimit,
          usedBefore: str(usage),
          usedAfter: str(usage + burn),
          spendable: str(raw)
        }
      }),
      'receipt ' + i
    )
  }
  assert.ok(burnCount > 1000 && capCount > 1000)
})
