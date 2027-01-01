import test from 'node:test'
import assert from 'node:assert/strict'
import { collect, available, normalizeAmount, instruction, checks } from '../utils/transferBatch.js'
import { transferChecker } from '../../shared/security/transfer-batch.js'
import { repaymentAnchor, matchesRepayment } from '../utils/walletJournal.js'
const owner = '8f4b8eea-0b53-4512-b9dc-596a6756f374'
const id = '6364ae32-e741-48d4-8fe1-60a78a009ce1'
const reference = '3364ae32-e741-48d4-8fe1-60a78a009ce1'
const assets = [
  { wallet: 'funding', asset: 'USDT', free: '10.00000001', held: '1' },
  { wallet: 'funding', asset: 'ETH', free: '0.002' },
  { wallet: 'funding', asset: 'BNB', free: '0.1' },
  { wallet: 'funding', asset: 'XLAN', free: '200' }
]
const split = { from: 'funding', to: 'futures', amount: '10', asset: 'USDT' }
const extra = { ...split, to: 'spot', amount: '0.00000001' }
const terms = {
  owner,
  id,
  quotedMs: 1000,
  expiresMs: 61000,
  items: [split, extra],
  balances: [
    {
      wallet: 'funding',
      asset: 'USDT',
      free: '10.00000001',
      held: '1',
      last: '9007199254740993',
      after: '0'
    },
    { wallet: 'spot', asset: 'USDT', free: '0', held: '0', last: '0', after: '0.00000001' },
    { wallet: 'futures', asset: 'USDT', free: '89071992547', held: '0', last: '9', after: '89071992557' }
  ]
}
const result = {
  kind: 'transfer_batch',
  owner,
  id,
  terms,
  seq: '1',
  atMs: 2000,
  postings: [
    { reference, debit: '9007199254740994', credit: '9007199254740995' },
    {
      reference: '4364ae32-e741-48d4-8fe1-60a78a009ce1',
      debit: '9007199254740996',
      credit: '9007199254740997'
    }
  ]
}
test('all coins obey destination, funding exclusions and eight-decimal available balances', () => {
  assert.deepEqual(
    collect(assets, 'funding', 'spot').map((x) => x.asset),
    ['USDT', 'ETH', 'BNB']
  )
  assert.deepEqual(
    collect(assets, 'funding', 'futures').map((x) => x.asset),
    ['USDT', 'BNB']
  )
  assert.deepEqual(
    collect(assets, 'funding', 'margin:ETH').map((x) => x.asset),
    ['USDT', 'ETH']
  )
  assert.equal(available(assets, [split, extra], 'funding', 'USDT', 1), '0.00000001')
  assert.equal(available(assets, [split, extra], 'funding', 'USDT'), '0')
  assert.equal(normalizeAmount('000.00000001'), '0.00000001')
  for (const n of ['0.000000001', '1.234567899', '-1', '1e-8', '0', '1000000000.00000001', 'NaN'])
    assert.equal(normalizeAmount(n), '')
})
test('reject circular funding, combined overdraw and unsupported cross-margin assets', () => {
  assert.deepEqual(instruction(assets, [split, extra]), { items: [split, extra] })
  for (const items of [
    [],
    [split, split],
    [split, { ...extra, amount: '1' }],
    [split, { ...extra, from: 'futures' }],
    [{ ...split, asset: 'ETH' }],
    [{ ...split, to: 'funding' }],
    [{ ...split, from: 'margin:BTC', to: 'margin:SOL', asset: 'BTC' }],
    Array(13).fill(split)
  ]) {
    assert.throws(() => instruction(assets, items))
  }
})
for (const [runtime, verify] of [
  ['App', checks],
  ['desk', transferChecker()]
]) {
  test(
    runtime + ' verifies amounts, posted order, receipt scope, and pagination with no floating point loss',
    () => {
      const q = { terms, serverMs: 1001, stamp: '0'.repeat(64) }
      assert.ok(verify.preview(q, owner, [split, extra]))
      assert.ok(!verify.preview(q, owner, [extra, split]))
      assert.ok(!verify.preview({ ...q, serverMs: terms.expiresMs }, owner, [split, extra]))
      assert.ok(verify.receipt(result, owner, terms))
      const page = { items: [result], owner, scope: 'mine', next: '1' }
      assert.ok(verify.page(page, owner, 'mine', { asset: 'USDT', reference }))
      assert.ok(!verify.page(page, owner, 'mine', { asset: 'SOL' }))
      assert.ok(!verify.page(page, owner, 'mine', { before: '1' }))
      assert.ok(!verify.page(page, owner, 'platform'))
      for (const modify of [
        (r) => (r.terms.balances[2].after = '89071992557.00000001'),
        (r) => r.terms.items.pop(),
        (r) => (r.terms.balances[0].held = '0'),
        (r) => (r.owner = id),
        (r) => (r.terms.balances[1].wallet = 'margin:BNB'),
        (r) => (r.atMs = r.terms.expiresMs),
        (r) => (r.postings[0].credit = r.postings[1].debit),
        (r) => (r.postings[1].reference = reference)
      ]) {
        const r = structuredClone(result)
        modify(r)
        assert.ok(!verify.receipt(r, owner, terms))
      }
    }
  )
}
test('both journal anchors check immutable reference, movement, reason, wallet and coin', () => {
  const line = {
    seq: '9007199254740995',
    wallet: 'futures',
    asset: 'BNB',
    ref: reference,
    reason: '账户划入'
  }
  const a = repaymentAnchor(line.seq, 'credit-' + reference, line.wallet, line.asset)
  assert.equal(a.before, '9007199254740996')
  assert.ok(matchesRepayment({ items: [line] }, a))
  assert.ok(!matchesRepayment({ items: [{ ...line, ref: id }] }, a))
  assert.ok(
    !matchesRepayment(
      { items: [line] },
      repaymentAnchor(line.seq, 'debit-' + reference, line.wallet, line.asset)
    )
  )
  assert.equal(repaymentAnchor(line.seq, 'credit-' + reference, line.wallet, 'ETH'), null)
})
