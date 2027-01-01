import test from 'node:test'
import assert from 'node:assert/strict'
import {
  newAccount,
  moveFunds,
  placeSpot,
  cancelOrder,
  settle,
  placeFuture,
  closeFuture,
  positionPnl,
  convertQuote,
  convert,
  subscribeEarn,
  redeemEarn,
  createP2P,
  finishP2P,
  marginAction,
  marginDebt,
  setAlert,
  createConversionPlan,
  cancelConversionPlan,
  resumeConversionPlan
} from '../services/ledger.js'

const pair = { symbol: 'BTCUSDT', base: 'BTC', quote: 'USDT', price: 50000 }
const order = { type: 'limit', side: 'buy', quantity: 0.01, limit: 48000 }
const at = 1700000000000
const tick = (price, time = at + 1000) => ({ BTCUSDT: { price, at: time } })

test('限价买入锁定 USDT，按更优市价成交并退还差额', () => {
  const b = newAccount(),
    o = placeSpot(b, pair, order, at)
  assert.equal(o.status, 'open')
  assert.equal(b.wallets.spot.USDT, 9520)
  assert.ok(settle(b, tick(47000), {}, at + 1000))
  assert.equal(o.fillPrice, 47000)
  assert.equal(b.wallets.spot.USDT, 9530)
  assert.equal(b.wallets.spot.BTC, 0.08999)
  assert.equal(o.fee, 0.00001)
  assert.equal(settle(b, tick(47000), {}, at + 1000), false)
  assert.throws(() => cancelOrder(b, o.id))
})
test('USDC/BTC 类交易对按实际计价币冻结与退款', () => {
  const b = newAccount(),
    p = { symbol: 'ETHBTC', base: 'ETH', quote: 'BTC', price: 0.03 }
  const o = placeSpot(b, p, { ...order, limit: 0.02, quantity: 0.5 }, at)
  assert.equal(b.wallets.spot.BTC, 0.07)
  cancelOrder(b, o.id)
  assert.equal(b.wallets.spot.BTC, 0.08)
})
test('市价卖单扣基础币并按收到的计价币收取手续费', () => {
  const b = newAccount()
  const o = placeSpot(b, pair, { side: 'sell', type: 'market', quantity: 0.01 }, at)
  assert.equal(b.wallets.spot.BTC, 0.07)
  assert.equal(b.wallets.spot.USDT, 10499.5)
  assert.equal(o.feeAsset, 'USDT')
})
test('触发和限价是两个条件，触发状态跨行情保留', () => {
  const b = newAccount(),
    o = placeSpot(b, pair, { ...order, type: 'stop', stop: 51000, limit: 50500 }, at)
  assert.equal(o.triggered, false)
  assert.ok(settle(b, tick(52000), {}, at + 1000))
  assert.equal(o.triggered, true)
  assert.equal(o.status, 'open')
  settle(b, tick(50400), {}, at + 2000)
  assert.equal(o.status, 'filled')
})
test('挂单撤销与重复撤单保持账本一致', () => {
  const b = newAccount(),
    o = placeSpot(b, pair, order, at)
  cancelOrder(b, o.id)
  assert.equal(b.wallets.spot.USDT, 10000)
  assert.throws(() => cancelOrder(b, o.id))
  assert.equal(b.wallets.spot.USDT, 10000)
})
test('无效输入、精度、最小金额及余额均会校验', () => {
  for (const n of [0, -1, 'Infinity', 'NaN', '0.000000001', 1e20, '', 9999]) {
    const b = newAccount()
    assert.throws(() => placeSpot(b, pair, { ...order, quantity: n }, at))
    assert.deepEqual(b, newAccount())
  }
})
test('新挂的委托不使用下单前的旧报价触发', () => {
  const b = newAccount(),
    o = placeSpot(b, pair, order, at)
  assert.equal(settle(b, tick(45000, at - 1000), {}, at + 1000), false)
  assert.equal(o.status, 'open')
})
test('划转、充提和不受支持的合约币种', () => {
  const b = newAccount()
  moveFunds(b, { mode: 'transfer', asset: 'USDT', from: 'spot', to: 'futures', quantity: 200 }, at)
  assert.equal(b.wallets.spot.USDT, 9800)
  assert.equal(b.wallets.futures.USDT, 2200)
  assert.equal(b.flows.length, 2)
  moveFunds(b, { mode: 'deposit', asset: 'ETH', to: 'spot', quantity: 0.5 }, at)
  moveFunds(b, { mode: 'withdraw', asset: 'ETH', from: 'spot', quantity: 0.25 }, at)
  assert.equal(b.wallets.spot.ETH, 1.45)
  assert.throws(() =>
    moveFunds(b, { mode: 'transfer', asset: 'ETH', from: 'spot', to: 'futures', quantity: 1 })
  )
})
test('合约挂单、开仓、未实现盈亏与平仓', () => {
  const b = newAccount(),
    o = placeFuture(
      b,
      'BTCUSDT',
      50000,
      { type: 'limit', limit: 48000, side: 'buy', margin: 100, leverage: 5 },
      at
    )
  assert.equal(b.wallets.futures.USDT, 1899.8)
  assert.equal(b.positions.length, 0)
  settle(b, {}, tick(48000), at + 1000)
  assert.equal(o.status, 'filled')
  assert.equal(b.positions.length, 1)
  const p = b.positions[0]
  assert.equal(positionPnl(p, 52800), 50)
  closeFuture(b, p.id, 52800, at + 2000)
  assert.equal(b.positions.length, 0)
  assert.ok(Math.abs(b.wallets.futures.USDT - 2049.58) < 1e-8)
  assert.throws(() => closeFuture(b, p.id, 52800))
})
test('合约限价单可撤，空仓向上跳空强平不透支', () => {
  const b = newAccount()
  const pending = placeFuture(
    b,
    'BTCUSDT',
    50000,
    { type: 'limit', limit: 51000, side: 'sell', margin: 100, leverage: 20 },
    at
  )
  cancelOrder(b, pending.id)
  assert.equal(b.wallets.futures.USDT, 2000)
  placeFuture(b, 'BTCUSDT', 50000, { type: 'market', side: 'sell', margin: 100, leverage: 20 }, at)
  settle(b, {}, tick(60000), at + 1000)
  assert.equal(b.positions.length, 0)
  assert.equal(b.wallets.futures.USDT, 1899.2)
  assert.equal(b.orders[0].intent, 'liquidate')
})
test('闪兑报价过期不扣款，确认后两边资产同时变动', () => {
  const b = newAccount(),
    q = convertQuote('USDT', 'ETH', 500, { USDT: 1, ETH: 2500 }, at)
  assert.throws(() => convert(b, q, at + 15000))
  assert.equal(b.wallets.spot.USDT, 10000)
  convert(b, q, at + 1000)
  assert.equal(b.wallets.spot.USDT, 9500)
  assert.equal(b.wallets.spot.ETH, 1.4)
})
test('活期持仓按实际时间计息且仅可赎回一次', () => {
  const b = newAccount()
  subscribeEarn(b, 'USDT', 1000, at)
  const id = b.savings[0].id
  redeemEarn(b, id, at + 365 * 86400000)
  assert.equal(b.wallets.spot.USDT, 10018)
  assert.throws(() => redeemEarn(b, id))
})
test('C2C 买单模拟支付和放币只能各执行一次', () => {
  const b = newAccount(),
    o = createP2P(b, { side: 'buy', fiat: 700, rate: 7, merchant: 'A', channel: '本机' }, at)
  assert.equal(b.fiat, 49300)
  assert.throws(() => finishP2P(b, o.id, 'filled', at))
  finishP2P(b, o.id, 'paid', at)
  assert.throws(() => finishP2P(b, o.id, 'cancelled', at))
  finishP2P(b, o.id, 'filled', at)
  assert.equal(b.wallets.funding.USDT, 1100)
  assert.throws(() => finishP2P(b, o.id, 'filled', at))
})
test('过期 C2C 卖单自动退回冻结资产', () => {
  const b = newAccount(),
    o = createP2P(b, { side: 'sell', fiat: 700, rate: 7, merchant: 'A', channel: '本机' }, at)
  assert.equal(b.wallets.funding.USDT, 900)
  settle(b, {}, {}, at + 15 * 60000)
  assert.equal(o.status, 'expired')
  assert.equal(b.wallets.funding.USDT, 1000)
})
test('逐仓限额、计息和还款流水按实际还款额记录', () => {
  const b = newAccount(),
    run = (op, n, time = at) => marginAction(b, 'BTC', op, n, 50000, time)
  run('deposit', 1000)
  assert.equal(b.wallets.spot.USDT, 9000)
  run('borrow', 1500)
  assert.equal(b.margin.BTC.cash, 2500)
  assert.throws(() => run('borrow', 501))
  assert.throws(() => run('withdraw', 300))
  assert.equal(marginDebt(b.margin.BTC, at + 365 * 86400000), 1590)
  run('repay', 2000, at + 365 * 86400000)
  assert.equal(b.margin.BTC.debt, 0)
  assert.equal(b.margin.BTC.cash, 910)
  assert.equal(b.flows[0].amount, -1590)
})
test('逐仓损失限制在本交易对，市价买入收取模拟费用', () => {
  const b = newAccount()
  for (const [op, n] of [
    ['deposit', 1000],
    ['borrow', 2000],
    ['buy', 0.06]
  ])
    marginAction(b, 'BTC', op, n, 50000, at)
  assert.equal(b.margin.BTC.units, 0.05994)
  settle(b, tick(20000), {}, at + 1000)
  assert.equal(b.margin.BTC.units, 0)
  assert.equal(b.margin.BTC.debt, 0)
  assert.equal(b.wallets.spot.USDT, 9000)
})
test('价格提醒单次触发，忽略历史报价', () => {
  const b = newAccount()
  setAlert(b, 'BTCUSDT', 51000, true, at)
  settle(b, tick(52000, at - 1), {}, at + 100)
  assert.equal(b.alerts[0].firedAt, 0)
  settle(b, tick(52000), {}, at + 1000)
  assert.equal(b.alerts[0].actual, 52000)
  assert.equal(settle(b, tick(53000), {}, at + 2000), false)
})

test('限价闪兑冻结、取消与报价达标成交', () => {
  const b = newAccount()
  const input = {
    mode: 'limit',
    from: 'USDT',
    to: 'BTC',
    quantity: 1000,
    target: '0.000025',
    interval: 'day'
  }
  let plan = createConversionPlan(b, input, { USDT: 1, BTC: 50000 }, at)
  assert.equal(b.wallets.spot.USDT, 9000)
  cancelConversionPlan(b, plan.id)
  assert.equal(b.wallets.spot.USDT, 10000)
  plan = createConversionPlan(b, input, { USDT: 1, BTC: 50000 }, at)
  settle(b, tick(40000), {}, at + 1000)
  assert.equal(plan.status, 'filled')
  assert.equal(b.wallets.spot.BTC, 0.105)
  assert.equal(b.wallets.spot.USDT, 9000)
  assert.throws(() => cancelConversionPlan(b, plan.id))
})
test('定投恢复前台后合并错过的周期，余额不足可暂停与恢复', () => {
  const b = newAccount()
  const plan = createConversionPlan(
    b,
    { mode: 'recurring', from: 'USDT', to: 'BTC', quantity: 6000, interval: 'day' },
    { USDT: 1, BTC: 50000 },
    at
  )
  const first = at + 7 * 86400000
  settle(b, tick(50000, first), {}, first)
  assert.equal(plan.executions, 1)
  assert.equal(b.wallets.spot.USDT, 4000)
  assert.equal(settle(b, tick(50000, first), {}, first), false)
  const due = plan.due
  settle(b, tick(50000, due), {}, due)
  assert.equal(plan.status, 'insufficient')
  assert.throws(() => resumeConversionPlan(b, plan.id, due))
  moveFunds(b, { mode: 'deposit', to: 'spot', asset: 'USDT', quantity: 2000 }, due)
  resumeConversionPlan(b, plan.id, due)
  settle(b, tick(50000, due + 1000), {}, due + 1000)
  assert.equal(plan.executions, 2)
  assert.equal(b.wallets.spot.USDT, 0)
})
