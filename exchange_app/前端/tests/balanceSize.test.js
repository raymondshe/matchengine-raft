import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, ref } from 'vue'
import {
  matchesBalanceProof,
  readBalanceSize,
  validBalanceProof,
  withBalanceLimit
} from '../utils/balanceSize.js'
import { useBalanceSize } from '../services/balanceSize.js'

const terms = {
  venue: 'spot',
  wallet: 'spot',
  side: 'buy',
  symbol: 'ETH',
  type: 'limit',
  price: '1999.99',
  unit: 'base',
  leverage: 1
}
const q = {
  ...terms,
  owner: 'user',
  contract: null,
  percent: 37,
  asset: 'USDT',
  limit: '18.5',
  available: '50',
  borrowable: '0',
  input: '0.0092',
  used: '18.399908',
  borrow: '0',
  step: '0.0001',
  feeRevision: '0',
  usable: true,
  notice: ''
}
const body = {
  kind: 'order',
  intent: 'open',
  contract: '',
  venue: 'spot',
  wallet: 'spot',
  symbol: 'ETH',
  side: 'buy',
  type: 'limit',
  price: '1999.99',
  quantity: q.input,
  feeRevision: '0'
}
const proof = {
  percent: 37,
  asset: 'USDT',
  limit: q.limit,
  available: q.available,
  borrowable: '0',
  borrowed: '0',
  used: q.used,
  price: q.price,
  quantity: q.input,
  feeRevision: '0'
}

test('按原账本币种、交易步长与整数比例核对金额，不接受其他账户或旧费率', () => {
  assert.equal(readBalanceSize(q, { ...terms, percent: 37 }, 'user'), q)
  assert.equal(readBalanceSize(q, { ...terms, percent: 37, intent: 'open', contract: '' }, 'user'), q)
  for (const x of [
    { owner: 'other' },
    { wallet: 'futures' },
    { borrow: '0.1' },
    { used: '18.51' },
    { limit: '18.50000001' },
    { input: '0.00001' },
    { price: '1999.98' }
  ])
    assert.throws(() => readBalanceSize({ ...q, ...x }, { ...terms, percent: 37 }, 'user'))
  assert.throws(() => withBalanceLimit({ ...body, feeRevision: '1' }, q))
  assert.throws(() => withBalanceLimit({ ...body, wallet: 'margin' }, q))
  assert.throws(() => withBalanceLimit({ ...body, type: 'market' }, q))
  assert.throws(() => withBalanceLimit({ ...body, price: '2000' }, q))
  const wrapped = withBalanceLimit(body, q)
  assert.deepEqual(wrapped.balanceLimit, { percent: 37, asset: 'USDT', amount: '18.5' })
  assert.equal(wrapped.orderKind, 'order')
  assert.ok(validBalanceProof(proof))
  assert.ok(matchesBalanceProof(proof, wrapped))
  assert.equal(validBalanceProof({ ...proof, available: '40' }), false)
  assert.equal(matchesBalanceProof({ ...proof, percent: 38 }, wrapped), false)
  assert.equal(matchesBalanceProof({ ...proof, price: '2001' }, wrapped), false)
  assert.equal(matchesBalanceProof({ ...proof, quantity: '0.0093' }, wrapped), false)
  assert.equal(validBalanceProof({ ...proof, used: '18.50000001' }), false)
})

test('比例请求按最后一次选择回填，手输、换设备、换方向和切后台使在途结果失效', async () => {
  const scope = effectScope(),
    calls = []
  const props = {
    terms: ref(terms),
    amount: ref('2'),
    owner: ref('user'),
    session: ref('first'),
    active: ref(true),
    request: (_url, _method, t) => new Promise((ok) => calls.push({ ok, t }))
  }
  const size = scope.run(() => useBalanceSize(props))
  try {
    const old = size.choose(25),
      latest = size.choose(37)
    calls[1].ok(q)
    await latest
    calls[0].ok({ ...q, percent: 25 })
    await old
    assert.equal(props.amount.value, '0.0092')
    assert.equal(size.percent.value, 37)
    props.terms.value = { ...terms }
    assert.ok(size.quote.value)
    props.terms.value = { ...terms, side: 'sell' }
    assert.equal(props.amount.value, '')
    assert.equal(size.quote.value, null)
    props.terms.value = terms
    for (const edit of [
      () => (props.amount.value = '0.221'),
      () => (props.session.value = 'next'),
      () => (props.active.value = false)
    ]) {
      const pull = size.choose(37)
      edit()
      calls.at(-1).ok(q)
      await pull
      assert.equal(size.quote.value, null)
    }
    props.active.value = true
    const tiny = size.choose(1)
    calls
      .at(-1)
      .ok({
        ...q,
        percent: 1,
        limit: '0.5',
        input: '0.0002',
        used: '0.399998',
        usable: false,
        notice: '不足最小委托金额'
      })
    await tiny
    assert.equal(props.amount.value, '')
    assert.equal(size.quote.value.usable, false)
    await size.choose(0)
    assert.equal(size.quote.value, null)
    assert.equal(size.percent.value, 0)
  } finally {
    scope.stop()
  }
})
