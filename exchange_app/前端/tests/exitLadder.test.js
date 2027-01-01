import test from 'node:test'
import assert from 'node:assert/strict'
import {
  allocation,
  spreadPrices,
  ladderDraft,
  buildLadder,
  validLadder,
  ladderLines,
  ladderPlotHeight,
  ladderTotals,
  totalSize,
  pendingLink,
  ladderSlot,
  validLadderAck
} from '../utils/exitLadder.js'

const owner = 'current',
  id = 'f38e4145-fd1e-4297-bafc-b40382677f49',
  batch = '11234567-725e-4f58-86b8-cc11b4ac266a'
const lot = { id, side: 'long', quantity: '3', closeable: '2.0001', valuation: {} }
const info = {
  exitContract: id,
  selected: lot,
  exitLadder: { version: 'd'.repeat(64), levels: [] },
  mark: { fresh: true, price: '100' },
  lastTrade: { price: '102' },
  symbol: 'SOLUSDT',
  exitCoverage: true,
  feeSchedule: { revision: '0', makerPpm: 0, takerPpm: 0 },
  exitPriceProtection: { revision: '2', bps: 400 }
}
const page = { owner, wallet: 'futures', symbol: 'SOL', rule: { revision: '1' } }
function draft() {
  const d = ladderDraft(info)
  d.levels.forEach((l, i) => {
    l.takeProfit.trigger = String(105 + i)
    l.stopLoss.trigger = '95'
  })
  return d
}
const build = (d) => buildLadder(d, info, owner, 'SOL', page)
test('分档按最小数量单位向前分配尾差，合计不超过可平量', () => {
  assert.deepEqual(allocation('3.0002', 3), ['1.0001', '1.0001', '1'])
  assert.deepEqual(allocation('1.0001', 3, 50), ['0.1667', '0.1667', '0.1666'])
  assert.throws(() => allocation('0.0003', 4))
  assert.throws(() => allocation('1', 2, 101))
  assert.equal(totalSize(draft().levels), '2.0001')
})
test('分档填价对多空方向向外取整，不以二进制小数比较触发价', () => {
  const d = draft()
  assert.deepEqual(spreadPrices(d, '100.01', 'long', '1'), [
    { takeProfit: '101.02', stopLoss: '99' },
    { takeProfit: '102.02', stopLoss: '98' }
  ])
  assert.deepEqual(spreadPrices({ ...d, mode: 'takeProfit' }, '100.01', 'short', '1'), [
    { takeProfit: '99' },
    { takeProfit: '98' }
  ])
  assert.throws(() => spreadPrices(d, '0.02', 'short', '0.1'))
  assert.throws(() => spreadPrices(d, '100', 'long', '65'))
})
test('每档独立限价，未选择一侧不带入旧参数，行情或数量变化时拒绝确认', () => {
  const d = draft()
  d.priceProtect = true
  d.mode = 'takeProfit'
  d.levels[0].takeProfit = {
    execution: 'limit',
    trigger: '105',
    priceMatch: 'OPPONENT',
    timeInForce: 'IOC',
    price: '5'
  }
  const b = build(d)
  assert.deepEqual(b.levels[0].takeProfit, {
    trigger: '105',
    execution: 'limit',
    priceMatch: 'OPPONENT',
    timeInForce: 'IOC'
  })
  assert.equal(b.levels[0].stopLoss, null)
  assert.equal(b.ruleRevision, '2')
  assert.equal(b.orderLimitRevision, '1')
  assert.throws(() => build({ ...d, version: 'f'.repeat(64) }))
  assert.throws(() => buildLadder(d, { ...info, mark: { fresh: false, price: '100' } }, owner, 'SOL', page))
  assert.throws(() => buildLadder(d, info, 'other', 'SOL', page))
  d.levels[1].quantity = '1.1'
  assert.throws(() => build(d))
})
test('允许共用一侧价格，拒绝同档重复和逆序，K 线对同价止损只标一次', () => {
  const d = draft(),
    b = build(d)
  const lines = ladderLines(
    b.levels.map((r, i) => ({ ...r, tier: i + 1, state: 'armed', workingType: 'mark' }))
  )
  assert.equal(lines.length, 3)
  assert.equal(lines.find((r) => r.kind === 'stopLoss').label, '止损×2·标记')
  d.levels[1].takeProfit.trigger = '105'
  assert.throws(() => build(d))
  d.levels[1].takeProfit.trigger = '104'
  assert.throws(() => build(d))
})
test('按账户与合约核对快照及恢复入口，接续仓位统计成交量，不重复计待触发档数', () => {
  assert.ok(validLadder(info, owner))
  assert.equal(validLadder({ ...info, exitContract: 'other' }, owner), false)
  const p = { key: 'original', nonce: 'f'.repeat(28), owner, body: build(draft()) }
  assert.deepEqual(pendingLink(p, owner, 'SOL'), { symbol: 'SOL', order: id })
  assert.equal(pendingLink(p, 'other', 'SOL'), null)
  assert.equal(pendingLink(p, owner, 'BTC'), null)
  assert.notEqual(ladderSlot('a', owner, 'SOL'), ladderSlot('b', owner, 'SOL'))
  assert.deepEqual(
    ladderTotals([
      { tier: 1, state: 'armed' },
      { tier: 1, state: 'armed' },
      { tier: 2, order: { state: 'open', filled: '0.3', remaining: '0.2' } },
      { tier: 3, order: { state: 'cancelled', filled: '0.1', remaining: '0.7' } }
    ]),
    { active: 1, filled: '0.4', resting: '0.2' }
  )
})
test('回执必须逐档匹配数量、顺序、组号、授权、费率名额版及总量', () => {
  const b = build(draft())
  const r = {
    owner,
    id: batch,
    contract: id,
    symbol: 'SOL',
    state: 'armed',
    strategy: 'ladder',
    workingType: 'mark',
    quantity: '2.0001',
    closeable: '2.0001',
    replaced: [],
    orderCapacity: {
      wallet: 'futures',
      kind: 'position_exit',
      symbol: 'SOL',
      scope: 'futures',
      revision: '1',
      immediateClose: false,
      maximum: { orders: 80, algo: 10, lists: 0 },
      usedBefore: { orders: 0, algo: 0, lists: 0 },
      additional: { orders: 4, algo: 4, lists: 0 }
    },
    exitLevels: b.levels.map((v, i) => ({
      owner,
      contract: id,
      id: i ? '21234567-725e-4f58-86b8-cc11b4ac266a' : batch,
      quantity: v.quantity,
      tier: i + 1,
      state: 'armed',
      termsDigest: 'a'.repeat(64),
      followPosition: true,
      coverageTerms: 'b'.repeat(64)
    }))
  }
  assert.ok(validLadderAck(r, owner, b))
  assert.equal(validLadderAck(r, 'other', b), false)
  assert.equal(validLadderAck({ ...r, quantity: '2' }, owner, b), false)
  assert.equal(validLadderAck({ ...r, exitLevels: [...r.exitLevels].reverse() }, owner, b), false)
  assert.equal(
    validLadderAck({ ...r, exitLevels: r.exitLevels.map((x) => ({ ...x, id: batch })) }, owner, b),
    false
  )
})
test('五档止盈止损保留十个价格标签，并单独为指标、仓位和时间轴留出高度', () => {
  const lines = ladderLines(
    Array.from({ length: 5 }, (_, i) => ({
      state: 'armed',
      tier: i + 1,
      workingType: 'mark',
      takeProfit: { trigger: String(105 + i) },
      stopLoss: { trigger: String(95 - i) }
    }))
  )
  assert.equal(lines.length, 10)
  assert.equal(ladderPlotHeight(lines.length + 4, false, false), 293)
  assert.equal(ladderPlotHeight(lines.length + 4, true, true), 425)
})
