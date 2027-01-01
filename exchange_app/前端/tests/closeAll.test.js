import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, ref } from 'vue'
import { useCloseAllActions, validBatchQuote, validBatchDetail } from '../services/closeAll.js'

const quote = {
  owner: 'alice',
  wallet: 'futures',
  serverTime: 1000,
  orders: 2,
  conditions: 1,
  released: '36.15',
  positions: [{ symbol: 'ETH', side: 'short', quantity: '0.4', lots: 2, bound: '2200' }],
  authorization: {
    signature: 'a'.repeat(64),
    terms: {
      revision: 'd'.repeat(64),
      expiresMs: 61000,
      limits: [{ symbol: 'ETH', isLong: false, price: '2200' }]
    }
  }
}
test('preview binds all reviewed directions and absolute prices; totals keep atomic precision', () => {
  assert.ok(validBatchQuote(quote, 'alice'))
  for (const bad of [
    { ...quote, owner: 'bob' },
    { ...quote, positions: [] },
    { ...quote, positions: [{ ...quote.positions[0], side: 'long' }] },
    { ...quote, positions: [{ ...quote.positions[0], bound: '2200.01' }] }
  ])
    assert.equal(validBatchQuote(bad, 'alice'), false)
  assert.ok(validBatchQuote({ ...quote, reason: '等待行情', authorization: null }, 'alice'))
  const data = {
    viewer: 'alice',
    batch: { id: 'one', owner: 'alice', state: 'done' },
    totals: [
      { symbol: 'ETH', side: 'short', lots: 2, waiting: 0,
        quantity: '9007199254740991.01', filled: '9007199254740991', otherClosed: '0', remaining: '0.01' }
    ],
    items: [],
    view: 'legs',
    filter: 'all'
  }
  assert.ok(validBatchDetail(data, 'alice', 'one', 'legs', 'all'))
  data.totals[0].remaining = '0.02'
  assert.equal(validBatchDetail(data, 'alice', 'one', 'legs', 'all'), false)
  Object.assign(data.totals[0], {
    quantity: '9223372036854775807.99999999',
    filled: '9223372036854775807.99999998',
    otherClosed: '0.00000001',
    remaining: '0'
  })
  assert.ok(validBatchDetail(data, 'alice', 'one', 'legs', 'all'))
  data.totals[0].remaining = '0.00000001'
  assert.equal(validBatchDetail(data, 'alice', 'one', 'legs', 'all'), false)
  data.totals = []
  data.batch.state = 'constructor'
  assert.equal(validBatchDetail(data, 'alice', 'one', 'legs', 'all'), false)
})
function harness() {
  const owner = ref('alice'),
    token = ref('one'),
    storage = new Map(),
    submitted = [],
    records = new Map()
  let fail = '',
    id = 0,
    hold
  const store = {
    get: (k) => storage.get(k),
    set: (k, v) => storage.set(k, v),
    remove: (k) => storage.delete(k)
  }
  async function request(path, method, body, nonce) {
    const uid = owner.value,
      k = uid + '/' + nonce
    if (path === '/command') {
      submitted.push({ k, body })
      if (fail === 'before') throw Error('offline')
      if (fail === 'wait')
        await new Promise((done) => {
          hold = done
        })
      const ack = { id: 'batch' + nonce, owner: uid, state: 'running' }
      records.set(k, ack)
      if (fail === 'after') throw Error('lost response')
      return ack
    }
    const batch = records.get(k)
    return {
      owner: uid,
      operation: nonce,
      status: batch ? 'posted' : body.abandon ? 'abandoned' : 'missing',
      batch
    }
  }
  const mount = () => {
    const scope = effectScope()
    const service = scope.run(() =>
      useCloseAllActions(owner, { token, origin: 'lan', store, request, newKey: () => String(++id) })
    )
    return { scope, service }
  }
  return {
    owner,
    token,
    storage,
    submitted,
    records,
    mount,
    fail: (v) => {
      fail = v
    },
    release: () => hold()
  }
}
const tick = () => new Promise((r) => setImmediate(r))
test('lost close-all response survives remount without resubmitting and stores only the request key', async () => {
  const h = harness(),
    one = h.mount()
  h.fail('after')
  await one.service.submit(quote)
  assert.ok(one.service.pending.value)
  assert.deepEqual([...h.storage.values()], ['1'])
  one.scope.stop()
  const two = h.mount()
  await tick()
  assert.equal(two.service.result.value.id, 'batch1')
  assert.equal(h.submitted.length, 1)
  assert.equal(h.storage.size, 0)
  two.scope.stop()
})
test('late replies cannot change the active user and missing submissions can be conclusively abandoned', async () => {
  const h = harness(),
    { service, scope } = h.mount()
  h.fail('wait')
  const pending = service.submit(quote)
  h.owner.value = 'bob'
  h.token.value = 'two'
  h.release()
  assert.equal(await pending, false)
  assert.equal(service.result.value, null)
  assert.equal(service.pending.value, '')
  h.owner.value = 'alice'
  h.token.value = 'three'
  await tick()
  assert.equal(service.result.value.id, 'batch1')
  h.fail('before')
  await service.submit(quote)
  await service.lookup()
  assert.equal(service.missing.value, true)
  assert.equal(await service.submit(quote), false)
  await service.lookup(true)
  assert.equal(service.pending.value, '')
  assert.equal(h.submitted.length, 2)
  scope.stop()
})

test('two open views reconcile the same pending request instead of posting another market close', async () => {
  const h = harness(),
    first = h.mount(),
    second = h.mount()
  h.fail('after')
  await first.service.submit(quote)
  assert.equal(await second.service.submit(quote), false)
  assert.equal(second.service.result.value.id, 'batch1')
  assert.equal(h.submitted.length, 1)
  await first.service.lookup()
  assert.equal(first.service.pending.value, '')
  first.scope.stop()
  second.scope.stop()
})
