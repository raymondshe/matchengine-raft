import test from 'node:test'
import assert from 'node:assert/strict'
import {
  vipTransferSource,
  vipEstimate,
  vipLevels,
  vipLevel,
  vipProgress,
  validVipEntry,
  validVipPage,
  validVipEffect,
  vipLabel
} from '../utils/vip.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'
const id = '4334cbaf-aba6-4150-b69a-255aae8648ef',
  order = 'ab8cbd09-d240-428c-b327-8c7600745ad8',
  owner = 'holder'
const ms = 1800000000000
const row = {
  seq: '9007199254741009',
  id,
  order,
  fill: '1700',
  revision: '1',
  atMs: ms,
  matchedMs: ms,
  settledMs: ms,
  volume: '200',
  xlan: '0.05',
  spot: '1000',
  perp: '0',
  wallet: 'spot',
  level: 1,
  percent: 5,
  venue: 'spot',
  side: 'buy',
  maker: false,
  symbol: 'ETH',
  bnb: null,
  xlanOffset: '0',
  xlanReceipt: null,
  asset: 'ETH',
  basis: '0.0001',
  amount: '0.000005',
  state: 'credited',
  movement: '90'
}
const progress = {
  level: 1,
  spot: '1200',
  perp: '0',
  xlan: '0.06',
  asOfMs: ms,
  expires: { atMs: ms + 2592000000, volume: '1000', venue: 'spot' }
}
const page = {
  owner,
  subject: owner,
  policy: { revision: '1', active: true, version: 1, atMs: ms - 2000 },
  scope: 'mine',
  windowMs: 2592000000,
  levels: vipLevels,
  summary: { progress, totals: [{ asset: 'ETH', amount: '0.000005' }], count: '2' },
  items: [row],
  serverMs: ms,
  next: null
}
test('逐仓和现货合计，永续独立达标，所有等级还要同时达到 XLAN 门槛', () => {
  for (const l of vipLevels.slice(1)) {
    assert.equal(vipLevel({ ...l, spot: '0' }), l.level)
    assert.equal(vipLevel({ ...l, perp: '0' }), l.level)
    assert.equal(vipLevel({ ...l, xlan: '0' }), 0)
  }
  assert.equal(vipLevel({ ...row, spot: '999.99999999', perp: '4999.99999999' }), 0)
  assert.equal(vipLevel({ ...row, xlan: '0.04999999' }), 0)
  assert.deepEqual(
    vipProgress(progress).map((q) => q.rest),
    ['8800', '50000', '0.44']
  )
  assert.deepEqual(vipProgress(vipLevels[5]), [])
})
test('按真实净费向下取八位，不重复返还已抵扣的手续费', () => {
  const vip = { id, level: 1, amount: '0.000004', asset: 'ETH' }
  const f = { vip, paid: '0.0001', asset: 'ETH', xlan: { refund: '0.00002' } }
  assert.ok(validVipEffect(f))
  assert.ok(validVipEffect({ ...f, paid: '0.00010001' }))
  assert.equal(validVipEffect({ ...f, vip: { ...vip, amount: '0.000005' } }), false)
  assert.equal(validVipEffect({ ...f, vip: { ...vip, asset: 'USDT' } }), false)
  assert.match(vipLabel(vip), /返 0.000004 ETH/)
  assert.ok(validVipEntry(row))
  for (const change of [
    { level: 2 },
    { percent: 10 },
    { basis: '0.0002' },
    { amount: '0.00000501' },
    { movement: null },
    { asset: 'BNB' },
    { state: 'dust' },
    { settledMs: ms - 1 }
  ])
    assert.equal(validVipEntry({ ...row, ...change }), false)
})
test('逐仓 BNB 扣款待定不预记返还，实收后只记 BNB', () => {
  const pending = {
    ...row,
    asset: null,
    amount: null,
    movement: null,
    settledMs: null,
    basis: null,
    bnb: 'pending',
    state: 'pending',
    wallet: 'margin:ETH'
  }
  assert.ok(validVipEntry(pending))
  assert.equal(validVipEntry({ ...pending, amount: '0' }), false)
  const done = {
    ...row,
    bnb: 'applied',
    asset: 'BNB',
    basis: '0.000375',
    amount: '0.00001875',
    wallet: 'margin:ETH'
  }
  assert.ok(validVipEntry(done))
  assert.equal(validVipEntry({ ...done, xlanOffset: '0.01' }), false)
})
test('VIP 查询需匹配账户、市场、活动规则及编号，客服只接收原凭证', () => {
  assert.ok(validVipPage(page, owner, { market: 'spot', credits: true, reference: order }))
  assert.equal(validVipPage(page, 'other'), false)
  assert.equal(validVipPage(page, owner, { market: 'margin' }), false)
  assert.equal(validVipPage(page, owner, { reference: 'fake' }), false)
  for (const change of [
    { scope: 'platform' },
    { subject: 'other' },
    { levels: vipLevels.slice(1) },
    { windowMs: 30 },
    { items: [row, row] },
    { next: row.seq }
  ])
    assert.equal(validVipPage({ ...page, ...change }, owner), false)
  const key = receiptFromRoute({ receiptType: 'vip', reference: id })
  assert.deepEqual(key, { type: 'vip', id })
  assert.equal(receiptQuantity({ ...row, key }), '资金到账 0.000005 ETH')
})
test('确认页以当前等级估计返费，不在 BNB、自动抵扣、条件委托或合约平仓承诺固定金额', () => {
  const response = { owner, serverMs: ms, progress: { ...progress, percent: 5 }, policy: page.policy }
  const order = {
    body: { venue: 'spot', type: 'limit' },
    fees: { asset: 'ETH', maker: '0.00005', taker: '0.0001' }
  }
  const profile = {
    xlanPreference: { mode: 'earn' },
    bnbFeePreference: { enabled: false, futures: { enabled: false } }
  }
  assert.deepEqual(vipEstimate(response, owner, order, profile), {
    level: 1,
    percent: 5,
    amounts: '挂单 0.0000025 / 吃单 0.000005 ETH'
  })
  const exit = {
    trade: { side: 'sell', fee: '0.29978' },
    request: { symbol: 'ETH' },
    bnb: { enabled: false },
    xlan: { mode: 'off' }
  }
  assert.equal(vipEstimate(response, owner, exit).amounts, '吃单 0.014989 USDT')
  for (const r of [
    { ...order, condition: {} },
    { ...order, body: { venue: 'perp', intent: 'close' } },
    { ...exit, bnb: { enabled: true } },
    { ...exit, xlan: { mode: 'auto' } }
  ])
    assert.equal(vipEstimate(response, owner, r, profile).amounts, '')
  assert.equal(vipEstimate(response, 'x', order, profile), null)
  assert.equal(
    vipEstimate({ ...response, policy: { ...response.policy, active: false } }, owner, order, profile),
    null
  )
  assert.equal(
    vipEstimate({ ...response, progress: { ...response.progress, percent: 6 } }, owner, order, profile),
    null
  )
})
test('划转页仅从本人单一已入账返费凭证取数，不能用委托号或其他币种替换', () => {
  assert.deepEqual(vipTransferSource(page, owner, id, 'ETH'), {
    id,
    asset: 'ETH',
    amount: row.amount,
    movement: row.movement
  })
  for (const args of [
    ['other', id, 'ETH'],
    [owner, order, 'ETH'],
    [owner, id, 'USDT']
  ])
    assert.equal(vipTransferSource(page, ...args), null)
  const zero = { ...row, amount: '0', state: 'dust', basis: '0.00000001', movement: null }
  assert.ok(validVipEntry(zero))
  assert.equal(vipTransferSource({ ...page, items: [zero] }, owner, id, 'ETH'), null)
})
