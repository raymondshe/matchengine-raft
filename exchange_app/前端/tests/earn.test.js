import test from 'node:test'
import assert from 'node:assert/strict'
import {
  earnRate,
  earnEstimate,
  earnQuantity,
  earnLimit,
  earnBody,
  earnMatches,
  validEarnOverview,
  validEarnHistory,
  validEarnReceipt
} from '../utils/earn.js'
import { publication, units } from '../../客服管理端/earn-rules.js'
import { receiptFromRoute } from '../utils/support.js'

const product = 'b4a54275-ead0-4171-9067-e0a58b2d636d',
  id = '62bcb377-42d5-421f-a8ce-92308c03b658'
const start = 1800000000
const t = { asset: 'USDT', product, bps: 365, start, ends: start + 86400 }
const position = { principal: '0.00000001', paid: '0', pending: '0', next: t.ends, available: '1.99999999' }
const item = { ...t, cap: '3', personal: '2', remaining: '2.00000001', state: 'open', revision: 2, position }
const funds = Object.fromEntries(
  ['USDT', 'BTC', 'ETH', 'BNB', 'SOL'].map((k) => [k, { funding: '2', spot: '0.00000001' }])
)
const page = { owner: 'me', time: start + 1, scope: 'mine', funds, products: [item] }
const sub = {
  ...t,
  owner: 'me',
  id,
  created: start + 1,
  seq: '999999999999999999',
  state: 'subscribe',
  through: start + 1,
  amount: '0.00000001',
  principalAfter: '0.00000001',
  paidAfter: '0',
  reward: '0',
  rewardCredit: null,
  debit: '121',
  credit: '122',
  account: 'spot'
}
const draft = { asset: 'USDT', cap: '2500', personal: '800', minutes: 43200, percent: '3.65' }

test('运营端按最高占用时间向上取整，顾客端预计奖励向下取整', () => {
  assert.equal(publication(draft).budget, '7.5')
  assert.equal(
    publication({ ...draft, cap: '0.00000001', personal: '0.00000001', minutes: 1, percent: '0.01' }).budget,
    '0.00000001'
  )
  assert.equal(earnEstimate('0.00000001', 1, 60), '0')
  assert.equal(earnEstimate('1000000000', 2000, 31536000), '200000000')
  assert.equal(earnEstimate('0.00000001', 500, -1), '0')
  assert.equal(earnRate(1), '0.01%')
  for (const minutes of [1, 60, 1440, 129600, 525600]) {
    for (const percent of ['0.01', '3.65', '8.22', '20']) {
      for (const cap of [
        '0.00000001',
        '8.68888888',
        '12345678.12345678',
        '999999999.99999999',
        '1000000000'
      ]) {
        const r = publication({ ...draft, cap, personal: cap, minutes, percent })
        const max = units(earnEstimate(cap, r.bps, minutes * 60))
        assert.ok([0n, 1n].includes(units(r.budget) - max))
      }
    }
  }
})
test('发布不能使用站内积分、负数、越界利率或超过八位小数的金额', () => {
  for (const bad of [
    { asset: 'XLAN' },
    { cap: '1' },
    { cap: '123.000000001' },
    { cap: '-24' },
    { cap: '1e4' },
    { cap: '1000000000.00000001' },
    { minutes: 0 },
    { minutes: 525601 },
    { minutes: 1.5 },
    { percent: '0' },
    { percent: '1.222' },
    { percent: '20.01' }
  ])
    assert.throws(() => publication({ ...draft, ...bad }))
})
test('产品显示须核对当前用户、期限、总额度和个人上限', () => {
  assert.ok(validEarnOverview(page, 'me'))
  assert.ok(!validEarnOverview(page, 'peer'))
  for (const bad of [{ scope: 'platform' }, { funds: {} }, { products: [item, item] }, { time: t.ends }])
    assert.ok(!validEarnOverview({ ...page, ...bad }, 'me'))
  for (const bad of [
    { asset: 'XLAN' },
    { bps: 2001 },
    { personal: '4' },
    { remaining: '3' },
    { state: 'full' },
    { state: 'constructor' },
    { revision: 0 },
    { position: { ...position, next: null } },
    { position: { ...position, available: '2' } }
  ])
    assert.ok(!validEarnOverview({ ...page, products: [{ ...item, ...bad }] }, 'me'))
})
test('申购从可用余额和额度中取小值，暂停申购时仍能赎回或领取', () => {
  assert.equal(earnLimit(item, funds, 'subscribe', 'funding'), '1.99999999')
  assert.equal(earnLimit(item, funds, 'subscribe', 'spot'), '0.00000001')
  assert.equal(earnQuantity('.00100', '10'), '0.001')
  for (const s of ['0', '1.00000001', '.000000001', '1e-9', '+1', '-1', '-0.5', '1.'])
    assert.equal(earnQuantity(s, '1'), '')
  const body = earnBody('subscribe', item, 'spot', '.00000001', funds)
  assert.deepEqual(body, {
    kind: 'earn_subscribe',
    product,
    revision: 2,
    account: 'spot',
    amount: '0.00000001'
  })
  assert.ok(earnMatches(sub, 'me', body))
  for (const change of [{ kind: 'earn_redeem' }, { amount: '1' }, { account: 'funding' }, { product: id }])
    assert.ok(!earnMatches(sub, 'me', { ...body, ...change }))
  const paused = { ...item, state: 'paused', position: { ...position, pending: '0.01' } }
  assert.equal(earnBody('subscribe', paused, 'spot', '.00000001', funds), null)
  assert.deepEqual(earnBody('redeem', paused, 'spot', '.00000001', funds), {
    kind: 'earn_redeem',
    product,
    account: 'spot',
    amount: '0.00000001'
  })
  assert.deepEqual(earnBody('collect', paused, 'spot', '', funds), { kind: 'earn_collect', product })
  assert.equal(earnBody('collect', { ...paused, state: 'settling' }, 'spot', '', funds), null)
})
test('凭证核对账户、原币、奖励流水、时点和到期转回方式', () => {
  assert.ok(validEarnReceipt(sub, 'me'))
  assert.ok(!validEarnReceipt(sub, 'other'))
  const end = { ...sub, state: 'mature', through: t.ends, created: t.ends + 100, principalAfter: '0' }
  assert.ok(validEarnReceipt(end, 'me'))
  for (const bad of [
    { reward: '0.01' },
    { account: 'funding' },
    { through: t.ends + 1 },
    { credit: sub.debit },
    { asset: 'XLAN' },
    { principalAfter: '1' }
  ])
    assert.ok(!validEarnReceipt({ ...end, ...bad }, 'me'))
  const claim = {
    ...sub,
    state: 'reward',
    debit: null,
    credit: null,
    rewardCredit: '44',
    paidAfter: '0.1',
    reward: '0.01',
    amount: '0.01'
  }
  assert.ok(validEarnReceipt(claim, 'me'))
  assert.ok(!validEarnReceipt({ ...claim, rewardCredit: null }, 'me'))
  assert.deepEqual(receiptFromRoute({ receiptType: 'earn', reference: id }), { type: 'earn', id })
})
test('历史翻页不截断大编号，过滤条件和回执归属一致', () => {
  const page = { owner: 'me', scope: 'mine', items: [sub], next: null }
  assert.ok(
    validEarnHistory(page, 'me', { before: '1000000000000000000', op: 'subscribe', id, asset: 'USDT' })
  )
  for (const bad of [{ before: sub.seq }, { op: 'redeem' }, { id: product }, { asset: 'BTC' }])
    assert.ok(!validEarnHistory(page, 'me', bad))
  assert.ok(!validEarnHistory({ ...page, items: [sub, sub] }, 'me'))
})
