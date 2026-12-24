import test from 'node:test'
import assert from 'node:assert/strict'
import {
  reductionPreview,
  validReduction,
  matchesReduction,
  reductionPoint
} from '../utils/conditionReductions.js'
import { conditionWindow, eventDurations } from '../utils/spotConditions.js'
import { chartDate } from '../utils/chart.js'

const planId = '00000000-0000-4000-8000-000000000001'
const orderId = '00000000-0000-4000-8000-000000000002'
const owner = '00000000-0000-4000-8000-000000000003'
function plan() {
  return {
    id: planId,
    wallet: 'spot',
    asset: 'USDT',
    symbol: 'ETH',
    side: 'buy',
    state: 'armed',
    quantity: '0.1',
    takeProfit: { price: '1950' },
    stopLoss: { price: '2100' },
    order: { id: orderId, state: 'open', price: '1950', preventedQuantity: '0' },
    reductionTerms: {
      orderId,
      state: 'armed',
      quantity: '0.1',
      remaining: '0.1',
      revision: '0',
      filled: '0',
      prevented: '0',
      orderReserve: '195',
      conditionReserve: '15'
    }
  }
}
function receipt() {
  return {
    kind: 'reduce_spot_condition',
    id: planId,
    orderId,
    owner,
    reference: '00000000-0000-4000-8000-000000000004',
    state: 'armed',
    side: 'buy',
    wallet: 'spot',
    symbol: 'ETH',
    asset: 'USDT',
    revision: '9',
    marketSeq: '182',
    marketAt: Date.parse('2026-11-21T15:59:59.987Z'),
    atMs: Date.parse('2026-11-21T16:02:08.132Z'),
    marketPrice: '2000',
    oldQuantity: '0.1',
    quantity: '0.07',
    oldRemaining: '0.1',
    remaining: '0.07',
    removed: '0.03',
    filled: '0',
    prevented: '0',
    reserveBefore: '210',
    reserved: '147',
    orderReleased: '58.5',
    conditionReleased: '4.5',
    released: '63'
  }
}

test('retained buy OCO splits book and condition collateral and freezes the inspected terms', () => {
  const p = plan(),
    draft = reductionPreview(p, '.0700')
  assert.deepEqual(
    [
      draft.quantity,
      draft.removed,
      draft.orderReleased,
      draft.conditionReleased,
      draft.released,
      draft.reserved
    ],
    ['0.07', '0.03', '58.5', '4.5', '63', '147']
  )
  assert.equal(draft.body.remaining, '0.07')
  p.reductionTerms.revision = '2'
  assert.equal(draft.body.expected.revision, '0')
  for (const qty of ['0', '.0001', '.01234', '0.1', '.11']) assert.throws(() => reductionPreview(p, qty))
})
test('an untriggered buy uses only conditional collateral and a margin sell releases ETH once', () => {
  const p = plan()
  p.order = null
  Object.assign(p.reductionTerms, { orderId: null, conditionReserve: '210', orderReserve: '0' })
  assert.deepEqual(
    [reductionPreview(p, '.06').orderReleased, reductionPreview(p, '.06').conditionReleased],
    ['0', '84']
  )
  const sell = plan()
  Object.assign(sell, { wallet: 'margin:ETH', side: 'sell', asset: 'ETH' })
  Object.assign(sell.reductionTerms, { orderReserve: '0.1', conditionReserve: '0' })
  assert.deepEqual(
    [reductionPreview(sell, '.08').released, reductionPreview(sell, '.08').reserved],
    ['0.02', '0.08']
  )
  sell.symbol = 'BTC'
  assert.throws(() => reductionPreview(sell, '.08'))
})
test('working limits preserve actual fills and separate pretrigger and posttrigger prevented size', () => {
  const p = plan()
  Object.assign(p, { state: 'working', quantity: '0.105' })
  Object.assign(p.order, { price: '2000', preventedQuantity: '0.005' })
  Object.assign(p.reductionTerms, {
    state: 'working',
    quantity: '0.105',
    filled: '0.035',
    prevented: '0.045',
    remaining: '0.025',
    orderReserve: '50',
    conditionReserve: '0'
  })
  const d = reductionPreview(p, '.001')
  assert.deepEqual([d.quantity, d.released, d.reserved], ['0.081', '48', '2'])
  p.order.state = 'filled'
  assert.throws(() => reductionPreview(p, '.001'), /变化/)
})
test('each trading pair enforces its native lot size with exact notional arithmetic', () => {
  for (const [symbol, smallest, invalid] of [
    ['BTC', '.01001', '.010001'],
    ['ETH', '.0101', '.01001'],
    ['BNB', '.011', '.0101'],
    ['SOL', '.011', '.0101']
  ]) {
    const p = plan()
    p.symbol = symbol
    p.stopLoss.price = '2100.23'
    p.reductionTerms.conditionReserve = '15.023'
    assert.doesNotThrow(() => reductionPreview(p, smallest))
    assert.throws(() => reductionPreview(p, invalid))
    if (symbol === 'BTC') assert.equal(reductionPreview(p, smallest).reserved, '21.0233023')
  }
})
test('inconsistent execution, cash totals, identities or side-specific collateral reject a purported receipt', () => {
  const r = receipt(),
    d = reductionPreview(plan(), '.07')
  assert.ok(validReduction(r))
  assert.ok(matchesReduction(r, d.body))
  for (const update of [
    { filled: '0.01' },
    { orderReleased: '50' },
    { marketSeq: '0' },
    { marketPrice: '0' },
    { asset: 'ETH' },
    { owner: 'other' },
    { state: 'cancelled' },
    { state: 'working' },
    { orderId: null },
    { quantity: '0' },
    { released: '62.99' }
  ]) {
    assert.equal(validReduction({ ...r, ...update }), false)
  }
  assert.equal(matchesReduction(r, { ...d.body, id: orderId }), false)
  assert.equal(
    matchesReduction(r, { ...d.body, expected: { ...d.body.expected, orderReserve: '193' } }),
    false
  )
  assert.equal(
    matchesReduction(r, {
      ...d.body,
      expected: { ...d.body.expected, orderReserve: '208', conditionReserve: '2' }
    }),
    false
  )
  assert.equal(matchesReduction(r, {}), false)
})
test('K-line pin and relative date windows follow the local fill even across midnight and a later acceptance', () => {
  const r = receipt(),
    point = reductionPoint(r)
  assert.equal(point.eventTime, r.marketAt)
  assert.equal(point.openTime, Date.parse('2026-11-21T15:59:00Z'))
  assert.equal(point.source, 'venue-spot')
  assert.equal(
    chartDate(point.eventTime, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS'),
    '2026-11-21 23:59:59.987'
  )
  assert.equal(chartDate(r.atMs, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS'), '2026-11-22 00:02:08.132')
  assert.equal(conditionWindow(point, 'quarterHour', r.atMs).label, '参考成交前后 15 分钟')
  assert.equal(conditionWindow(point, 'day', r.atMs).end, r.atMs)
  assert.equal(reductionPoint({ ...r, symbol: 'OTHER' }), null)
})

test('all seven event windows select a frame, clamp a live window and retain one authentic print', () => {
  const r = receipt(),
    p = reductionPoint(r)
  for (const [key, [radius, label]] of Object.entries(eventDurations)) {
    const full = conditionWindow(p, key, p.eventTime + 35 * 86400000)
    assert.equal(full.start, Math.floor((r.marketAt - radius) / 1000) * 1000)
    assert.equal(full.end, r.marketAt + radius)
    assert.equal(full.label, '参考成交前后 ' + label)
    assert.equal(conditionWindow(p, key, r.marketAt + 600).end, r.marketAt + 600)
  }
  assert.equal(conditionWindow(p, 'minute', r.atMs).frame, '1s')
  for (const source of ['mark', 'mark-archive'])
    assert.equal(conditionWindow({ ...p, source }, 'minute', r.atMs).frame, '1m')
  assert.equal(conditionWindow(p, 'toString', r.atMs), null)
  assert.equal(conditionWindow(p, 'week', r.marketAt - 1000).end, r.marketAt)
})
test('the exact execution-to-acceptance window uses two immutable timestamps even across dates', () => {
  const r = receipt(),
    p = reductionPoint(r),
    w = conditionWindow(p, 'toReceipt', r.marketAt)
  assert.equal(w.label, '最近成交至减量受理')
  assert.equal(w.start, Date.parse('2026-11-21T15:59:59Z'))
  assert.equal(w.end, r.atMs)
  assert.equal(conditionWindow({ ...p, eventKind: 'expiry' }, 'toReceipt'), null)
  assert.equal(conditionWindow(reductionPoint({ ...r, atMs: r.marketAt - 1000 }), 'toReceipt'), null)
  assert.equal(reductionPoint(r).eventTime, r.marketAt)
})

test('financed OCO reduction splits the book and standby borrowed reserves and verifies the actual net returns',()=>{
  const p=plan()
  p.wallet='margin:ETH';p.marginCredit={autoRepayAtCancel:true}
  Object.assign(p.reductionTerms,{orderBorrowReserve:'165',conditionBorrowReserve:'15'})
  const r=reductionPreview(p,'.07')
  assert.equal(r.creditReleased,'33')
  const ack={...receipt(),wallet:'margin:ETH',marginReturn:{creditReleased:'33',repaid:'30',available:'33',receipt:owner}}
  assert.ok(matchesReduction(ack,r.body))
  for(const patch of [{available:'63'},{repaid:'34'},{creditReleased:'70'},{receipt:null}])
    assert.equal(validReduction({...ack,marginReturn:{...ack.marginReturn,...patch}}),false)
  assert.equal(matchesReduction({...receipt(),wallet:'margin:ETH'},r.body),false)
})
