import test from 'node:test'
import assert from 'node:assert/strict'
import {
  listReductionPreview,
  validListReduction,
  validListTerms,
  matchesListMovement
} from '../utils/spotListReductions.js'

const id = '8614b991-1f4d-4c91-869d-ee65f6c80d0a',
  owner = '2821f703-eb0b-4899-b939-068fdd43cfbb'
function group(sizing = 'proceeds') {
  const terms = {
    revision: '0',
    orderRevision: '0',
    symbol: 'ETH',
    wallet: 'spot',
    side: 'buy',
    price: '2000',
    quantity: '0.1',
    remaining: '0.06',
    filled: '0.04',
    prevented: '0',
    reserve: '120',
    borrowed: '0',
    repayOnCancel: false,
    lastFill: '3',
    lockedProceeds: sizing === 'proceeds' ? '0.039948' : null,
    sizing,
    pendingQuantity: sizing === 'fixed' ? '0.1' : null
  }
  return {
    id,
    owner,
    state: 'waiting',
    listRevision: '0',
    symbol: 'ETH',
    wallet: 'spot',
    sizing,
    specified: terms.pendingQuantity,
    stopLoss: { execution: 'limit', price: '1850', trigger: '1900' },
    takeProfit: { execution: 'maker', price: '2200' },
    working: { ...terms, state: 'open' },
    proceeds: sizing === 'proceeds' ? { held: terms.lockedProceeds } : null,
    reductionTerms: terms
  }
}
function receipt(body) {
  return {
    id,
    owner,
    kind: body.kind,
    leg: body.leg,
    before: { ...body.expected },
    remaining: body.remaining,
    revision: '5',
    createdMs: 1735000000000,
    asset: 'USDT',
    wallet: 'spot',
    symbol: 'ETH',
    amendment: body.leg === 'working' ? '9' : null,
    movement: body.leg === 'working' ? '42' : null,
    repayment: null,
    repaid: '0',
    released: body.leg === 'working' ? '60' : '0',
    available: body.leg === 'working' ? '60' : '0'
  }
}

test('partially filled working order keeps received asset and returns only revised quote reserve', () => {
  const r = group()
  assert(validListTerms(r))
  const preview = listReductionPreview(r, 'working', '0.0300')
  assert.deepEqual(
    [preview.workingTotal, preview.released, preview.body.remaining, preview.body.expected.lockedProceeds],
    ['0.07', '60', '0.03', '0.039948']
  )
  assert(validListReduction(receipt(preview.body), preview.body))
  assert.throws(() => listReductionPreview(r, 'pending', '.03'))
  for (const value of ['.06', '0', '-1', '.00001', 'NaN'])
    assert.throws(() => listReductionPreview(r, 'working', value))
  assert(!validListTerms({ ...r, proceeds: { held: '0' } }))
  assert(!validListTerms({ ...r, working: { ...r.working, filled: '0.05' } }))
})
test('fixed sides share one reduced quantity with both price filters and no current money movement', () => {
  const r = group('fixed'),
    p = listReductionPreview(r, 'pending', '.045')
  assert.equal(p.released, '0')
  assert.equal(p.workingTotal, '0.1')
  assert.throws(() => listReductionPreview(r, 'pending', '.0026'))
  assert.throws(() => listReductionPreview(r, 'pending', '.11'))
  assert(validListReduction(receipt(p.body), p.body))
  const forged = { ...receipt(p.body), movement: '1' }
  assert(!validListReduction(forged, p.body))
  assert(!validListReduction({ ...receipt(p.body), leg: 'working' }, p.body))
})
test('reconnection receipt pins the confirmed order, fixed terms, release and principal repayment', () => {
  const row = group('fixed')
  row.wallet = 'margin:ETH'
  row.reductionTerms = { ...row.reductionTerms, wallet: row.wallet, borrowed: '100', repayOnCancel: true }
  const { body } = listReductionPreview(row, 'working', '.03')
  const proof = { ...receipt(body), wallet: row.wallet, repaid: '40', available: '20', repayment: id }
  assert(validListReduction(proof, body))
  for (const bad of [
    { available: '0', repaid: '60' },
    { available: '60' },
    { asset: 'ETH' },
    { before: { ...body.expected, revision: '8' } },
    { wallet: 'spot' },
    { remaining: '0.02' },
    { id: owner }
  ])
    assert(!validListReduction({ ...proof, ...bad }, body))
})

test('a wallet link accepts only the same account, revision and exact posted deltas', () => {
  const { body } = listReductionPreview(group(), 'working', '.03'),
    r = receipt(body)
  const flow = {
    listReduction: { order: id, revision: '5' },
    seq: '42',
    ref: id,
    reason: '改单退回多余冻结',
    wallet: 'spot',
    asset: 'USDT',
    free_delta: '60',
    held_delta: '-60'
  }
  assert(matchesListMovement(r, flow, owner))
  assert(!matchesListMovement(r, { ...flow, free_delta: '50' }, owner))
  assert(!matchesListMovement(r, flow, id))
  assert(!matchesListMovement(r, { ...flow, seq: '43' }, owner))
})
