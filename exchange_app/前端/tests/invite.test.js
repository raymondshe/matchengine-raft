import test from 'node:test'
import assert from 'node:assert/strict'
import {
  inviteTransferSource,
  validShares,
  inviteLink,
  validInvitePage,
  validInviteEffect,
  shareAmount,
  inviteRate,
  validAck,
  validPending
} from '../utils/invite.js'
import { validFillFee } from '../utils/tradeFees.js'
const code = 'XLABCDEF345678',
  owner = 'edcc63f0-cec2-453d-836f-a161a44d4083',
  id = 'b639412b-2a7a-48d2-a5ab-a14de310210c'
const binding = { code, spot: 4, perp: 7, atMs: 1234 }
const row = { id, asset: 'ETH', amount: '0.00002', state: 'credited', pct: 4 }
const credit = {
  ...row,
  code,
  wallet: 'funding',
  created: 6,
  atMs: 6999,
  direction: 'friend',
  movement: '32',
  order: owner,
  market: 'spot',
  symbol: 'ETH',
  basis: '0.0005',
  fill: '8'
}
const q = { view: 'credits', limit: 10 }
const r = {
  actor: owner,
  owner,
  scope: 'mine',
  view: 'credits',
  policy: { active: true, atMs: 1111, version: 1, afterFill: '0', revision: '1' },
  serverMs: 12345,
  next: null,
  items: [credit],
  summary: {
    limit: 20,
    links: 1,
    live: 1,
    joined: 1,
    balance: '0.5',
    rate: 15,
    binding,
    totals: [{ asset: 'ETH', inviter: '0', friend: '0.00002' }]
  }
}
test('registration links contain only the H5 origin and a matching code', () => {
  const origin = 'https://127.0.0.1:9392'
  assert.equal(inviteLink(origin, code), origin + '/#/pages/platform/index?screen=invite&code=' + code)
  for (const v of [
    'file:///app',
    origin + '?token=x',
    'https://a@b',
    'javascript:void(0)',
    'https://a/b',
    origin + '#x'
  ])
    assert.equal(inviteLink(v, code), '')
  for (const v of [code.toLowerCase(), code + '&next=a', code.slice(1), code + 'X', null])
    assert.equal(inviteLink(origin, v), '')
  assert.ok(validShares(binding))
  for (const n of [-1, 11, 1.3, '3', false, null]) assert.equal(validShares({ ...binding, perp: n }), false)
})
test('thresholds, precision and independent rounding for each party', () => {
  assert.deepEqual(['0', '0.49999999', '0.5', '4.99999999', '5', '-1'].map(inviteRate), [
    10,
    10,
    15,
    15,
    20,
    null
  ])
  assert.equal(shareAmount('0.00000019', 5), '0')
  assert.equal(shareAmount('0.0000002', 5), '0.00000001')
  assert.equal(shareAmount('92233720368.54775807', 19), '17524406870.02407403')
  assert.equal(shareAmount('1e-8', 1), null)
})
test('a fee receipt must match the credited asset, net amount and current settlement status', () => {
  const f = { invite: row, paid: '0.0005', asset: 'ETH', ratePpm: 1000, revision: '1', waived: '0' }
  assert.ok(validFillFee(f))
  for (const change of [{ asset: 'USDT' }, { amount: '0.00005' }, { state: 'zero' }, { pct: 6 }, { pct: 11 }])
    assert.equal(validFillFee({ ...f, invite: { ...row, ...change } }), false)
  assert.equal(validInviteEffect(null), false)
  assert.equal(validInviteEffect({ ...f, bnbDiscount: { state: 'pending' } }), false)
  assert.ok(
    validInviteEffect({ ...f, paid: '0.0008', xlan: { refund: '0.0002' }, vip: { amount: '0.0001' } })
  )
  for (const [state, pct, paid] of [
    ['dust', 5, '0.0000001'],
    ['zero', 0, '1'],
    ['excluded', 6, '0.0005']
  ])
    assert.ok(validInviteEffect({ ...f, paid, invite: { ...row, amount: '0', state, pct } }))
})
test('signed page rejects foreign UID, stale filters, duplicates and inconsistent member splits', () => {
  assert.ok(validInvitePage(r, owner, q))
  for (const change of [
    { actor: id },
    { owner: id },
    { items: [credit, credit] },
    { scope: 'platform' },
    { summary: { ...r.summary, rate: 20 } },
    { items: [{ ...credit, market: 'perp' }] },
    { items: [{ ...credit, movement: null }] }
  ])
    assert.equal(validInvitePage({ ...r, ...change }, owner, q), false)
  for (const change of [{ asset: 'SOL' }, { market: 'perp' }, { id: owner }, { direction: 'inviter' }])
    assert.equal(validInvitePage(r, owner, { ...q, ...change }), false)
})
test('inviter only sees own credits and an aggregate number of friends', () => {
  const x = {
    ...row,
    atMs: 6543,
    created: 6,
    code,
    direction: 'inviter',
    wallet: 'funding',
    market: 'margin',
    movement: '31'
  }
  const check = (patch) => validInvitePage({ ...r, items: [{ ...x, ...patch }] }, owner, q)
  assert.ok(check({}))
  for (const k of ['order', 'fill', 'symbol', 'basis', 'xlan', 'guest', 'email', 'owner'])
    assert.equal(check({ [k]: 'hidden' }), false)
  const link = { ...binding, joined: 3, traded: 1, retiredMs: null }
  const page = { ...r, view: 'links', items: [link] }
  assert.ok(validInvitePage(page, owner, { view: 'links', limit: 10, active: 'true' }))
  assert.equal(validInvitePage(page, owner, { view: 'links', limit: 10, active: 'false' }), false)
})
test('resolve only accepts an exact command and a matching account, kind and code', () => {
  const body = { kind: 'invite_retire', code },
    p = { owner, body, nonce: 'abcde-fghij-12345', key: 'A' }
  const ack = { owner, ...body, atMs: 6543 }
  assert.ok(validAck(ack, p))
  assert.equal(validAck({ ...ack, code: 'XL123456789ABC' }, p), false)
  assert.equal(validAck({ ...ack, owner: id }, p), false)
  assert.equal(validPending({ ...p, body: { ...body, verification: {} } }, owner), false)
  assert.equal(
    validPending({ ...p, body: { kind: 'invite_create', spot: 0, perp: 5, expected: '1' } }, owner),
    true
  )
})
test('transfer hints require a single personal credit to funding, matched by ID and asset', () => {
  assert.deepEqual(inviteTransferSource(r, owner, id, 'ETH'), {
    id,
    asset: 'ETH',
    amount: '0.00002',
    movement: '32',
    direction: 'friend'
  })
  for (const args of [
    [r, owner, id, 'BNB'],
    [r, id, id, 'ETH'],
    [r, owner, owner, 'ETH'],
    [{ ...r, items: [{ ...credit, movement: null, amount: '0', state: 'excluded' }] }, owner, id, 'ETH']
  ])
    assert.equal(inviteTransferSource(...args), null)
})
