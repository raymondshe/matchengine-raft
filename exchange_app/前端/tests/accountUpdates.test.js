import test from 'node:test'
import assert from 'node:assert/strict'
import {
  accountSnapshot,
  accountUpdate,
  sameAccountCursor,
  validAccountCursor
} from '../utils/accountUpdates.js'
import { accountSubscription } from '../services/accountStream.js'

const zero = { orders: '0', movements: '0', fills: '0' },
  tip = { orders: '2', movements: '17', fills: '12' }
const who = 'alice',
  other = 'bob'
const row = {
  symbol: 'ETH',
  wallet: 'spot',
  side: 'buy',
  quantity: '1',
  remaining: '0.75',
  price: '20',
  stp_prevented: '0',
  state: 'open'
}
const report = { ...row, order: 'limit', revision: '2' }
const order = { ...row, id: 'limit', uid: who, stream_seq: '9007199254740994' }
const fill = {
  order: 'limit',
  side: 'buy',
  symbol: 'ETH',
  wallet: 'spot',
  seq: '12',
  price: '20',
  quantity: '0.25',
  amount: '5',
  atMs: 1730000000567,
  role: 'maker'
}
const delta = {
  event: 'update',
  owner: who,
  from: zero,
  cursor: tip,
  orders: [order],
  orderReports: [report, { ...report, revision: '1', remaining: '1' }],
  wallets: [{ wallet: 'spot', asset: 'ETH', free: '0.25', held: '0' }],
  movements: [
    {
      stream_seq: '17',
      uid: who,
      wallet: 'spot',
      asset: 'ETH',
      free_delta: '0.25',
      held_delta: '0',
      free_after: '0.25',
      held_after: '0'
    }
  ],
  executions: [fill],
  chartVersions: [{ symbol: 'ETH', wallet: 'spot', revision: '3' }],
  positionSummary: { open: 0 }
}
const baseline = () => ({
  user: { id: who },
  orders: [],
  wallets: [],
  movements: [],
  chartVersions: [],
  positionSummary: { open: 0 },
  accountStream: { owner: who, cursor: zero, latestOrder: null, executions: [] }
})
test('lossless private sequence validation at the SQLite integer boundary', () => {
  assert.ok(validAccountCursor({ ...tip, orders: '9223372036854775807' }))
  for (const bad of ['01', '-1', 1, '9223372036854775808', '1e3', ''])
    assert.equal(validAccountCursor({ ...tip, fills: bad }), false)
})
test('completed wallet and order state plus the exact private fill are applied once', () => {
  const base = baseline(),
    next = accountUpdate(base, delta)
  assert.deepEqual(next.orders, [order])
  assert.deepEqual(next.accountStream.executions, [fill])
  assert.deepEqual(next.wallets, delta.wallets)
  assert.equal(next.accountStream.latestOrder, report)
  assert.equal(accountUpdate(next, delta), next)
  assert.equal(base.accountStream.latestOrder, null)
})
test('a delayed HTTP response cannot undo a newer fill and still refreshes other account sections', () => {
  const atStart = baseline(),
    live = accountUpdate(atStart, delta),
    late = Object.assign(baseline(), { supportUnread: true })
  const merged = accountSnapshot(live, late, atStart)
  assert.deepEqual(merged.accountStream, live.accountStream)
  assert.deepEqual(merged.orders, live.orders)
  assert.ok(merged.supportUnread)
  assert.equal(accountSnapshot(live, late, live), late)
  assert.equal(
    accountSnapshot(
      live,
      { ...late, user: { id: other }, accountStream: { ...late.accountStream, owner: other } },
      atStart
    ).accountStream.owner,
    other
  )
})
test('invalid owner, discontinuity, fill terms and unexpected wallet rows require a fresh snapshot', () => {
  for (const patch of [
    { owner: other },
    { from: { ...zero, fills: '3' } },
    { orders: [{ ...order, uid: other }] },
    { executions: [{ ...fill, amount: '1' }] },
    { movements: [{ ...delta.movements[0], uid: other }] },
    { orderReports: [report] },
    { orderReports: [{ ...report, revision: '1' }] }
  ]) {
    assert.throws(() => accountUpdate(baseline(), { ...delta, ...patch }))
  }
})
test('older open orders survive the 150 recent orders and close correctly outside that window', () => {
  const base = baseline(),
    first = '9007199254740000'
  base.orders = [
    { ...order, id: 'old', stream_seq: first },
    ...Array.from({ length: 150 }, (_, i) => ({
      ...order,
      id: 'recent' + i,
      state: 'filled',
      stream_seq: String(BigInt(first) + BigInt(i + 1))
    }))
  ]
  const current = accountUpdate(base, delta)
  assert.ok(current.orders.some((r) => r.id === 'old'))
  const to = { ...tip, orders: '3' },
    closed = { ...base.orders[0], state: 'expired_in_match' }
  const result = accountUpdate(current, {
    event: 'update',
    owner: who,
    from: tip,
    cursor: to,
    orders: [closed],
    orderReports: [{ ...report, order: 'old', state: closed.state, revision: '3' }],
    chartVersions: [],
    positionSummary: { open: 0 }
  })
  assert.equal(result.orders.length, 150)
  assert.equal(
    result.orders.some((r) => r.id === 'old'),
    false
  )
})
function fixture() {
  let clock = 1000,
    model = baseline(),
    reloads = 0
  const sockets = [],
    states = [],
    credentials = [],
    pending = []
  const connect = ({ url }) => {
    assert.ok(url.endsWith('/account/stream'))
    const s = {
      onError(f) {
        this.error = f
      },
      onClose(f) {
        this.closed = f
      },
      onMessage(f) {
        this.message = (v) => f({ data: JSON.stringify(v) })
      },
      close() {
        this.ended = true
      },
      send(o) {
        this.sent = JSON.parse(o.data)
      }
    }
    sockets.push(s)
    return s
  }
  const stream = accountSubscription({
    owner: who,
    url: 'wss://fixture/api/account/stream',
    connect,
    cursor: () => model.accountStream.cursor,
    now: () => clock,
    random: () => 0,
    status: (s) => states.push(s),
    authorize: (c) => {
      credentials.push(c)
      return new Promise((r) => pending.push(r))
    },
    apply: (m) => {
      model = accountUpdate(model, m)
    },
    reload: async () => {
      reloads++
      model = baseline()
    }
  })
  return {
    stream,
    sockets,
    states,
    credentials,
    pending,
    advance: (n) => {
      clock += n
      stream.tick()
    },
    get model() {
      return model
    },
    get reloads() {
      return reloads
    }
  }
}
const challenge = { event: 'challenge', challenge: '50000000-0000-4000-a000-000000000001' },
  proof = { owner: who, proof: 'a'.repeat(64) }
test('only the one-connection proof is sent, subsequent ready and update frames share its cursor', async () => {
  const f = fixture(),
    s = f.sockets[0],
    pending = s.message(challenge)
  f.pending[0](proof)
  await pending
  assert.deepEqual(s.sent, { ...proof, cursor: zero })
  await s.message({ event: 'ready', owner: who, cursor: zero })
  await s.message(delta)
  assert.equal(f.states.at(-1), 'live')
  assert.ok(sameAccountCursor(f.model.accountStream.cursor, tip))
  s.closed()
  f.advance(1000)
  assert.equal(f.sockets.length, 2)
  const retry = f.sockets[1].message(challenge)
  f.pending[1](proof)
  await retry
  assert.deepEqual(f.sockets[1].sent.cursor, tip)
})
test('gap or revoked account resynchronizes once; stale callbacks after logout or hiding cannot publish', async () => {
  const f = fixture(),
    s = f.sockets[0],
    pending = s.message(challenge)
  f.pending[0](proof)
  await pending
  await s.message({ ...delta, from: { ...zero, fills: '5' } })
  await new Promise((r) => setTimeout(r, 0))
  assert.equal(f.reloads, 1)
  assert.equal(f.states.at(-1), 'resync')
  await s.message(delta)
  assert.ok(sameAccountCursor(f.model.accountStream.cursor, zero))
  f.advance(1001)
  const reconnect = f.sockets[1].message(challenge)
  f.stream.stop()
  f.pending[1](proof)
  await reconnect
  assert.equal(f.sockets[1].sent, undefined)
})
test('unanswered connections back off and revoked grants trigger a private HTTP recheck', async () => {
  const f = fixture()
  f.advance(17000)
  assert.equal(f.states.at(-1), 'fallback')
  f.advance(1000)
  await f.sockets[1].message({ event: 'unavailable', code: 401 })
  await new Promise((r) => setTimeout(r, 0))
  assert.equal(f.reloads, 1)
})

test('order list subscriptions finish the current read and coalesce rapid revisions into one follow-up', async () => {
  const { effectScope, ref, nextTick } = await import('vue')
  const { useExitPages } = await import('../services/exitPages.js')
  const scope = effectScope(),
    token = ref('session'),
    path = ref('/orders/history'),
    revision = ref('1'),
    reads = []
  try {
    const page = scope.run(() =>
      useExitPages(path, {
        token,
        revision,
        validate: () => true,
        request: () => new Promise((resolve) => reads.push(resolve))
      })
    )
    for (const r of ['2', '3', '4']) {
      revision.value = r
      await nextTick()
    }
    assert.equal(reads.length, 1)
    reads[0]({ items: ['first'], next: null })
    await nextTick()
    await Promise.resolve()
    assert.deepEqual(page.items.value, ['first'])
    await new Promise((r) => setTimeout(r, 110))
    assert.equal(reads.length, 2)
    reads[1]({ items: ['second'], next: null })
    await Promise.resolve()
    assert.deepEqual(page.items.value, ['second'])
  } finally {
    scope.stop()
  }
})
