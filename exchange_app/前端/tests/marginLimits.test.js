import test from 'node:test'
import assert from 'node:assert/strict'
import { validLimits, limitDraft, loanEffect, confirmedLimit, limitGap } from '../utils/marginLimits.js'
import {
  factors,
  validLimitHistory,
  nextLimitVersion,
  validLimitRecord
} from '../../shared/security/margin-limits.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'
import { marginEstimate } from '../utils/marginCredit.js'

const eth = {
  free: '0',
  held: '0.15',
  principal: '0',
  interest: '0',
  owed: '0',
  pool: '0.01',
  maxBorrow: '0.01'
}
const usdt = {
  free: '50',
  held: '0',
  principal: '150',
  interest: '0',
  owed: '150',
  pool: '300',
  maxBorrow: '50'
}
const options = factors.map((factor, i) => ({
  factor,
  quote: ['0', '0', '50', '150', '250'][i],
  base: i < 2 ? '0' : '0.01',
  within: i >= 2
}))
const a = {
  symbol: 'ETH',
  wallet: 'margin:ETH',
  markPrice: '2000',
  fresh: true,
  assets: { ETH: eth, USDT: usdt },
  leverageLimit: { factor: '2', revision: '2', current: '1.7500', hasDebt: true, cooling: false, options }
}
const id = 'aab18b6c-4aaa-4567-9032-9cf26b4bd753'
const row = {
  symbol: 'ETH',
  asset: 'ETH',
  wallet: 'margin:ETH',
  factor: '1.5',
  amount: '1.5',
  previous: '2',
  id,
  changedMs: 1700000000123,
  created: 1700000000,
  revision: '3',
  draws: 0,
  transfers: 0,
  state: 'lowered'
}
const page = { owner: 'a', symbol: 'ETH', revision: '3', factor: '1.5', next: '3', items: [row] }
test('五个倍数逐项核验双币可借额度，锁定资产计入净值且受出借池约束', () => {
  assert.ok(validLimits(a, 'ETH'))
  const q = limitDraft(a, '1.5')
  assert.equal(q.within, false)
  assert.deepEqual(q.command, { kind: 'margin_limit', factor: '1.5', symbol: 'ETH', expected: '2' })
  assert.equal(limitDraft(a, '1').quote, '0')
  assert.equal(limitDraft(a, '2').changed, false)
  assert.equal(limitDraft(a, '2.50'), null)
  assert.equal(limitDraft(a, '3').quote, '250')
  assert.equal(limitDraft(a, '3').base, '0.01')
  assert.equal(validLimits(a, 'BTC'), false)
})
test('忽略不一致的额度和错误的持仓信息', () => {
  for (const patch of [
    { current: '1.7499' },
    { revision: '0' },
    { factor: '2.5' },
    { options: options.slice(1) },
    { hasDebt: false },
    { cooling: true }
  ]) {
    assert.equal(validLimits({ ...a, leverageLimit: { ...a.leverageLimit, ...patch } }, 'ETH'), false)
  }
  for (const patch of [{ base: '0.025' }, { quote: '50.00000001' }, { within: false }, { factor: '2.5' }]) {
    const bad = structuredClone(a)
    Object.assign(bad.leverageLimit.options[2], patch)
    assert.equal(validLimits(bad, 'ETH'), false)
  }
  for (const patch of [{ interest: '0.00000001' }, { free: '1e10' }, { pool: '49' }, { maxBorrow: '51' }])
    assert.equal(validLimits({ ...a, assets: { ...a.assets, USDT: { ...usdt, ...patch } } }, 'ETH'), false)
})
test('按原币计算借款增量、利息与借后杠杆，超出一个最小单位即拒绝', () => {
  assert.deepEqual(loanEffect(a, 'USDT', '20'), {
    coin: 'USDT',
    multiple: '1.8500',
    debt: '170',
    factor: '2',
    interest: '0.00328767'
  })
  assert.equal(loanEffect(a, 'USDT', '50').multiple, '2.0000')
  assert.equal(loanEffect(a, 'ETH', '.01').multiple, '1.8500')
  assert.equal(loanEffect(a, 'ETH', '0.01000001'), null)
  for (const value of ['0', '50.00000001', '-1', '0.000000001', '1e1', 'Infinity'])
    assert.equal(loanEffect(a, 'USDT', value), null)
  assert.equal(loanEffect(a, 'BTC', '1'), null)
  const body = {
    wallet: 'margin',
    symbol: 'ETH',
    quantity: '0.04',
    price: '1950',
    side: 'buy',
    sideEffectType: 'MARGIN_BUY'
  }
  const m = marginEstimate(body, a)
  assert.equal(m.borrow, '28')
  assert.equal(loanEffect(a, m.spend, m.borrow).multiple, '1.8900')
  assert.throws(() => marginEstimate({ ...body, quantity: '.1' }, a))
})
test('冷静期不放宽，报价过期隐藏试算，不影响查看原设置', () => {
  const p = structuredClone(a)
  p.leverageLimit.cooling = true
  for (const c of Object.values(p.assets)) c.maxBorrow = '0'
  for (const r of p.leverageLimit.options) {
    r.quote = '0'
    r.base = '0'
  }
  assert.ok(validLimits(p, 'ETH'))
  assert.ok(limitDraft(p, '3').blocked)
  assert.equal(limitDraft(p, '1.5').blocked, false)
  assert.equal(loanEffect(p, 'USDT', '0.1'), null)
  p.leverageLimit.cooling = false
  p.fresh = false
  p.markPrice = null
  p.leverageLimit.current = null
  for (const r of p.leverageLimit.options) r.within = null
  assert.ok(validLimits(p, 'ETH'))
  assert.equal(loanEffect(p, 'USDT', '1'), null)
})
test('设置凭证必须绑定同一账户、交易对、前后倍数和连续版本', () => {
  const pick = limitDraft(a, '1.5')
  assert.ok(confirmedLimit({ owner: 'a', marginLimit: row }, 'a', pick))
  assert.equal(confirmedLimit({ owner: 'b', marginLimit: row }, 'a', pick), false)
  assert.equal(confirmedLimit({ owner: 'a', marginLimit: row }, 'a', { ...pick, expected: '1' }), false)
  assert.ok(validLimitHistory(page, 'a', 'ETH', null, 1))
  assert.equal(validLimitHistory(page, 'b', 'ETH', null, 1), false)
  assert.equal(validLimitHistory(page, 'a', 'ETH', '5', 1), false)
  assert.equal(validLimitHistory(page, 'a', 'ETH', null, 2), false)
  assert.equal(nextLimitVersion('99999999999999999'), '100000000000000000')
  for (const patch of [
    { previous: '1.5' },
    { state: 'raised' },
    { symbol: 'SOL' },
    { asset: 'BTC' },
    { amount: '2' },
    { created: 10 },
    { revision: '03' }
  ]) {
    assert.equal(validLimitRecord({ ...row, ...patch }, 'ETH'), false)
  }
})
test('超限补足试算分别处理本账户还款、增加净资产、1 倍和过期报价', () => {
  assert.deepEqual(limitGap(a, '1.5'), {
    clear: false,
    deposit: '100',
    repay: { amount: '50', coin: 'USDT' }
  })
  assert.deepEqual(limitGap(a, '1'), { clear: true, deposit: null, repay: null })
  assert.equal(limitGap(a, '2'), null)
  assert.equal(limitGap({ ...a, fresh: false }, '1.5'), null)
  const pinned = structuredClone(a)
  Object.assign(pinned.assets.USDT, { free: '49.99999999', held: '0.00000001' })
  assert.equal(limitGap(pinned, '1.5').repay, null)
  const tiny = structuredClone(a)
  Object.assign(tiny.assets.USDT, { free: '50.00000001' })
  tiny.leverageLimit.current = '1.7499'
  tiny.leverageLimit.options[2].quote = '50.00000001'
  tiny.leverageLimit.options[3].quote = '150.00000001'
  tiny.leverageLimit.options[4].quote = '250.00000002'
  tiny.assets.USDT.maxBorrow = '50.00000001'
  assert.equal(limitGap(tiny, '1.5').repay.amount, '50')
})
test('客服只传设置凭证编号，列表按倍数展示', () => {
  const key = { type: 'margin_limit', id }
  assert.deepEqual(receiptFromRoute({ receiptType: key.type, reference: id }), key)
  assert.equal(receiptQuantity({ key, ...row }), 'ETH/USDT · 杠杆上限 1.5×')
})
