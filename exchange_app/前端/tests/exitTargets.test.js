import test from 'node:test'
import assert from 'node:assert/strict'
import { exitCommand, exitDraft, validExitPlan } from '../utils/positionExits.js'
import { targetRequest, targetIssue, checkedTarget, targetReceipt } from '../utils/exitTargets.js'

const at = 1797169080000
const lot = {
  id: 'lot',
  side: 'long',
  entry: '100',
  quantity: '2',
  closeable: '1.2',
  margin: '20',
  valuation: { ownTriggered: false, pairedTriggered: false }
}
const info = {
  selected: lot,
  exitContract: 'lot',
  exitPlan: null,
  feeSchedule: { revision: '1', makerPpm: 200, takerPpm: 500 },
  serverTime: at,
  mark: { price: '100', fresh: true, atMs: at - 10 },
  lastTrade: { price: '101' },
  frozen: false
}
const terms = {
  atMs: at,
  expiresMs: at + 120000,
  leg: 'stopLoss',
  workingType: 'mark',
  mode: 'roi',
  target: '-20.49',
  targetNet: '-2.049',
  trigger: '98',
  quantity: '1',
  sizeMode: 'fixed',
  positionQuantity: '2',
  closeable: '1.2',
  positionMargin: '20',
  entry: '100',
  initialMargin: '10',
  gross: '-2',
  exitFee: '0.049',
  feeRevision: '1',
  takerPpm: 500,
  net: '-2.049',
  roi: '-20.49'
}
const estimate = { stamp: 'b'.repeat(64), terms }
function edit() {
  const d = exitDraft(lot, null, 'mark')
  d.sizeMode = 'fixed'
  d.quantity = '1.0000'
  d.takeProfit = { trigger: '108', execution: 'limit', price: '107', timeInForce: 'FOK' }
  d.stopLoss = { trigger: '98', execution: 'market', estimate }
  return d
}
const spec = targetRequest(edit(), info, 'SOL', 'stopLoss', 'roi', '20.4900', true)
test('单仓触发线只使用实际可平数量，零目标不带负号，金额不能使用科学计数法', () => {
  assert.deepEqual(spec, {
    contract: 'lot',
    symbol: 'SOL',
    exitRole: 'taker',
    sizeMode: 'quantity',
    size: '1',
    targetMode: 'roi',
    target: '-20.49',
    triggerLeg: 'stopLoss',
    triggerSource: 'mark'
  })
  for (const quantity of ['', '2', '.00001', '0', '-1'])
    assert.throws(() => targetRequest({ ...edit(), quantity }, info, 'SOL', 'stopLoss', 'roi', '0', false))
  const all = exitDraft(lot, null, 'contract')
  const r = targetRequest(all, info, 'SOL', 'takeProfit', 'net', '0.00', true)
  assert.equal(r.target, '0')
  assert.equal(r.triggerSource, 'contract')
  assert.equal(r.sizeMode, 'available')
  assert.ok(!('size' in r))
  for (const s of ['', '-3', '1e2', 'NaN', '1,000', '1000000001', '.123456789'])
    assert.throws(() => targetRequest(all, info, 'SOL', 'takeProfit', 'net', s, false))
})
test('核对完整试算再填价，拒绝错户、过期、费率改变和已越线的行情', () => {
  const r = {
    ...terms,
    request: spec,
    owner: 'trader',
    serverMs: at,
    mark: info.mark,
    band: { low: '90', high: '110' },
    atMark: { equity: '20', maintenance: '1' },
    feeSchedule: info.feeSchedule,
    positionSide: 'long',
    leverage: 10,
    notional: '100',
    exitNotional: '98',
    hold: '0',
    feeBuffer: '0',
    free: '200',
    openFee: '0',
    exit: '98',
    exitFeeDue: '0.049',
    raw: '-2',
    paired: '109.45',
    liquidation: '90.5',
    warning: '91',
    ownAtExit: false,
    pairedAtExit: false,
    breakEven: '100.06',
    comparison: [],
    unavailable: null,
    draft: {
      intent: 'close',
      contract: lot.id,
      quantity: '1',
      symbol: 'SOL',
      side: 'sell',
      price: '98',
      leverage: 10
    },
    triggerEstimate: estimate
  }
  const check = (x) => checkedTarget(x, spec, 'trader', edit(), info)
  assert.deepEqual(check(r), estimate)
  for (const patch of [
    { owner: 'someone' },
    { exit: '97' },
    { ownAtExit: true },
    { pairedAtExit: true },
    { triggerEstimate: null },
    { triggerEstimate: { ...estimate, terms: { ...terms, net: '1' } } }
  ])
    assert.throws(() => check({ ...r, ...patch }))
  for (const changed of [
    { feeSchedule: { ...info.feeSchedule, revision: '2' } },
    { selected: { ...lot, margin: '21' } },
    { selected: { ...lot, closeable: '1' } },
    { mark: { price: '98', fresh: true } },
    { serverTime: at + 120000 }
  ])
    assert.ok(targetIssue(estimate, edit(), { ...info, ...changed }, 'stopLoss'))
})
test('止损按收益率反推，保留另一侧限价与 FOK，改量或改触发来源须重算', () => {
  const d = edit(),
    body = exitCommand(d, info, 'SOL')
  assert.deepEqual(body.takeProfit, d.takeProfit)
  assert.deepEqual(body.stopLoss, { trigger: '98', execution: 'market' })
  assert.deepEqual(body.triggerEstimates.stopLoss, estimate)
  assert.equal(body.strategy, 'targetFixed')
  for (const change of [
    { quantity: '1.1' },
    { sizeMode: 'all' },
    { workingType: 'contract' },
    { stopLoss: { ...d.stopLoss, trigger: '99' } },
    { stopLoss: { ...d.stopLoss, execution: 'limit', price: '97' } }
  ])
    assert.throws(() => exitCommand({ ...d, ...change }, info, 'SOL'))
  const actual = { triggerEstimates: { stopLoss: terms } }
  assert.ok(targetReceipt(actual, body))
  assert.equal(!!targetReceipt({}, body), false)
  assert.equal(!!targetReceipt({ triggerEstimates: { stopLoss: { ...terms, roi: '1' } } }, body), false)
})
test('历史试算独立于当前行情，逐项核对数量、金额、触发价和净收益率', () => {
  const p = {
    strategy: 'fixed',
    state: 'triggered',
    id: 'exit',
    contract: 'lot',
    side: 'long',
    symbol: 'SOL',
    workingType: 'mark',
    quantity: '1',
    takeProfit: null,
    stopLoss: { trigger: '98', execution: 'market', price: null },
    observedPrice: '97',
    order: null,
    triggerEstimates: { stopLoss: terms }
  }
  assert.ok(validExitPlan(p))
  for (const patch of [
    { target: '-22' },
    { feeRevision: '0' },
    { net: '0' },
    { initialMargin: '9' },
    { entry: '101' },
    { exitFee: '0' },
    { atMs: at - 1 },
    { quantity: '0.1' },
    { gross: '10' },
    { roi: '100' },
    { trigger: '99' }
  ])
    assert.ok(!validExitPlan({ ...p, triggerEstimates: { stopLoss: { ...terms, ...patch } } }))
})

test('修改原目标单须明确保留价格或重算，不把旧回执当成新报价', () => {
  const plan = {
    id: 'prior',
    contract: lot.id,
    strategy: 'fixed',
    workingType: 'mark',
    quantity: '1',
    state: 'armed',
    stopLoss: { trigger: '98', execution: 'market', price: null },
    triggerEstimates: { stopLoss: terms }
  }
  const d = exitDraft(lot, plan, 'contract')
  const current = { ...info, exitPlan: plan }
  assert.deepEqual(d.stopLoss.priorTarget, terms)
  assert.equal(d.stopLoss.estimate, undefined)
  assert.throws(() => exitCommand(d, current, 'SOL'), /沿用价格/)
  delete d.stopLoss.priorTarget
  const kept = exitCommand(d, current, 'SOL')
  assert.equal(kept.stopLoss.trigger, '98')
  assert.equal(kept.triggerEstimates, undefined)
  d.stopLoss.estimate = estimate
  assert.equal(exitCommand(d, current, 'SOL').strategy, 'targetFixed')
})
