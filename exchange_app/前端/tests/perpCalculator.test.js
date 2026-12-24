import test from 'node:test'
import assert from 'node:assert/strict'
import {
  calcInput,
  markTick,
  roiText,
  openExposure,
  validScenario,
  sameDraft
} from '../utils/perpCalculator.js'

const user = 'trader'
const spec = {
  symbol: 'SOL',
  side: 'long',
  entry: '100',
  leverage: 10,
  openRole: 'taker',
  exitRole: 'taker',
  sizeMode: 'budget',
  size: '10.05',
  targetMode: 'price',
  target: '105'
}
const q = {
  owner: user,
  request: spec,
  serverMs: 1700000000123,
  mark: { price: '100', atMs: 1700000000110, fresh: true },
  band: { low: '90', high: '110' },
  atMark: { equity: '10', maintenance: '0.5' },
  feeSchedule: { revision: '1', makerPpm: 200, takerPpm: 500 },
  positionSide: 'long',
  quantity: '1',
  leverage: 10,
  entry: '100',
  exit: '105',
  notional: '100',
  exitNotional: '105',
  initialMargin: '10',
  feeBuffer: '0.05',
  hold: '10.05',
  free: '200',
  openFee: '0.05',
  exitFee: '0.0525',
  exitFeeDue: '0.0525',
  raw: '5',
  gross: '5',
  net: '4.8975',
  roi: '48.975',
  breakEven: '100.11',
  targetNet: null,
  liquidation: '90.4522613',
  warning: '90.9090909',
  paired: null,
  ownAtExit: false,
  pairedAtExit: false,
  unavailable: null,
  comparison: [
    [1, '100', '100.05', '4.8975', null, '1.999'],
    [2, '50', '50.05', '9.795', '50.25125628', '3.996'],
    [3, '33.33333334', '33.38333334', '14.69249999', '67.00167503', '5.991'],
    [5, '20', '20.05', '24.4875', '80.40201005', '9.975'],
    [10, '10', '10.05', '48.975', '90.4522613', '19.9004']
  ].map(([leverage, margin, hold, roi, liquidation, maxQuantity]) => ({
    leverage,
    margin,
    hold,
    roi,
    liquidation,
    maxQuantity
  })),
  draft: {
    intent: 'open',
    price: '100',
    quantity: '1',
    symbol: 'SOL',
    side: 'buy',
    leverage: 10,
    contract: null
  }
}
const accepts = (x) => validScenario(x, spec, user)
test('试算数量、价格和订单确认的预留金额按最小单位精确处理', () => {
  assert.equal(calcInput('.0100', 2), '0.01')
  assert.equal(calcInput('0.0001', 4), '0.0001')
  for (const s of ['0.012', '-5', 'NaN', '1e2', '1,000', '1000000000.01', '1.000000000'])
    assert.equal(calcInput(s, 2), '')
  assert.equal(markTick('99.995'), '100')
  assert.equal(roiText('-10.124991'), '-10.1249%')
  const open = { venue: 'perp', leverage: 3, quantity: '1' }
  assert.deepEqual(openExposure(open, '100', '0.05'), {
    notional: '100',
    initial: '33.33333334',
    total: '33.38333334'
  })
  assert.equal(openExposure({ ...open, intent: 'close' }, '100', '0.05'), null)
  assert.equal(openExposure({ ...open, venue: 'spot' }, '100', '0.05'), null)
})
test('预算模式校验五档杠杆、费率、权益和拟填入的订单字段', () => {
  assert.ok(accepts(q))
  for (const f of [
    (r) => (r.owner = 'other'),
    (r) => (r.request.entry = '99'),
    (r) => (r.draft.side = 'sell'),
    (r) => (r.draft.leverage = 1),
    (r) => (r.draft.symbol = 'BTC'),
    (r) => (r.draft.quantity = '2'),
    (r) => (r.draft.price = '105'),
    (r) => (r.draft.submit = true),
    (r) => (r.openFee = '0'),
    (r) => (r.net = '5'),
    (r) => (r.gross = '0'),
    (r) => (r.roi = '49'),
    (r) => (r.mark.fresh = false),
    (r) => (r.band.low = '89.99'),
    (r) => (r.hold = '10'),
    (r) => r.comparison.reverse(),
    (r) => (r.comparison[2].margin = '33.33333333'),
    (r) => (r.comparison[4].liquidation = '80'),
    (r) => (r.comparison[3].maxQuantity = '9.9751'),
    (r) => (r.feeSchedule.takerPpm = 501),
    (r) => (r.free = '0'),
    (r) => (r.initialMargin = '9.99'),
    (r) => (r.draft.intent = 'close')
  ]) {
    const bad = structuredClone(q)
    f(bad)
    assert.equal(accepts(bad), false, String(f))
  }
  const larger = { ...spec, size: '10.1' }
  assert.equal(validScenario({ ...q, request: larger }, larger, user), false)
})
test('持仓部分平仓只计本次费用，按可平数量和释放保证金验证亏损目标', () => {
  const req = {
    symbol: 'SOL',
    contract: 'lot',
    sizeMode: 'quantity',
    size: '1',
    exitRole: 'taker',
    targetMode: 'net',
    target: '-2.049'
  }
  const close = {
    ...q,
    request: req,
    closeable: '1.2',
    positionQuantity: '2',
    positionMargin: '20',
    comparison: [],
    hold: '0',
    feeBuffer: '0',
    raw: '-2',
    gross: '-2',
    openFee: '0',
    exit: '98',
    exitNotional: '98',
    exitFee: '0.049',
    exitFeeDue: '0.049',
    net: '-2.049',
    roi: '-20.49',
    targetNet: '-2.049',
    breakEven: '100.06',
    paired: '109.45273632',
    draft: { ...q.draft, price: '98', intent: 'close', contract: 'lot', side: 'sell' }
  }
  assert.ok(validScenario(close, req, user))
  for (const patch of [
    { initialMargin: '20' },
    { openFee: '0.05' },
    { positionMargin: '25' },
    { targetNet: '0' },
    { closeable: '0.9' },
    { draft: { ...close.draft, contract: 'other' } }
  ]) {
    assert.equal(validScenario({ ...close, ...patch }, req, user), false)
  }
  const byPct = { ...req, targetMode: 'roi', target: '-20.49' }
  assert.ok(validScenario({ ...close, request: byPct }, byPct, user))
})
test('没有新鲜行情仍可查看，禁止沿用已失效、余额变化或费率变化的草稿', () => {
  const stale = { ...q, mark: null, atMark: null, band: null, draft: null, unavailable: '标记价尚未更新' }
  assert.ok(accepts(stale))
  assert.equal(sameDraft(q, stale), false)
  assert.ok(sameDraft(q, structuredClone(q)))
  assert.ok(sameDraft(q, { ...q, serverMs: q.serverMs + 1 }))
  for (const delta of [
    { free: '199' },
    { owner: 'another' },
    { feeSchedule: { ...q.feeSchedule, revision: '2' } },
    { closeable: '1' },
    { initialMargin: '11' }
  ])
    assert.equal(sameDraft(q, { ...q, ...delta }), false)
})
