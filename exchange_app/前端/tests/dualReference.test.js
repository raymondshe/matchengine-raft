import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import {
  proofReader,
  dualRules,
  dualSource,
  ppmText,
  dualStatus
} from '../../shared/security/dual-reference.js'
const symbol = 'SOL',
  t = 1797155853000
function quote(atMs = t) {
  return {
    symbol,
    atMs,
    receivedMs: atMs + 11,
    mark: '100.00000001',
    index: '100.25',
    markPpm: 1,
    indexPpm: 5000,
    bitget: { atMs, mark: '100.000000004999999999999999', index: '100.5' },
    mexc: { atMs: atMs - 1, mark: '100.000000005', index: '100' }
  }
}
function page(r = quote()) {
  return {
    symbol,
    source: dualSource,
    feed: { source: dualSource },
    boundMs: t - 999999,
    serverMs: t + 10000,
    rules: dualRules,
    items: [r],
    next: null
  }
}
for (const [title, reader] of [
  ['管理端', proofReader()],
  ['顾客端', proofReader(Decimal)]
]) {
  test(title + '按小数文本分别舍入和复算均价、偏差及原始报价', () => {
    const q = quote(),
      opts = { symbol, at: t, mark: q.mark, index: q.index }
    assert.ok(reader(page(), opts))
    for (const change of [
      { symbol: 'ETH' },
      { mark: '100' },
      { index: '100.2500' },
      { markPpm: 0 },
      { indexPpm: 5001 },
      { mexc: { ...q.mexc, mark: '1e2' } },
      { bitget: { ...q.bitget, index: '100.50000001' } },
      { bitget: { ...q.bitget, mark: '-100' } },
      { receivedMs: t - 1 },
      { bitget: { ...q.bitget, atMs: t - 5002 } },
      { mexc: { ...q.mexc, atMs: t - 5001 } },
      { atMs: t - 1 }
    ]) {
      assert.equal(reader(page({ ...q, ...change }), { symbol }), false)
    }
    for (const patch of [{ symbol: 'ETH' }, { mark: '99' }, { index: '99' }, { at: t + 1 }])
      assert.equal(reader(page(), { ...opts, ...patch }), false)
  })
  test(title + '分页时拒绝旧来源、错误游标和重复采样', () => {
    const q = { symbol, limit: 2 }
    const p = { ...page(), items: [quote(), quote(t - 1)], next: t - 1 }
    assert.ok(reader(p, q))
    for (const patch of [
      { next: t },
      { source: 'spot-ticker' },
      { feed: { source: 'bitget-usdt-futures' } },
      { rules: { ...dualRules, maxSkewMs: 6000 } },
      { serverMs: t - 1 },
      { items: [quote(), quote()], next: null },
      { items: [quote()], next: t }
    ]) {
      assert.equal(reader({ ...p, ...patch }, q), false)
    }
    assert.equal(reader(p, { ...q, before: t }), false)
    assert.equal(reader(p, { ...q, at: t }), false)
  })
}
test('价差和异常状态展示清晰', () => {
  assert.deepEqual([0, 1, 100, 5000].map(ppmText), ['0%', '0.0001%', '0.01%', '0.5%'])
  assert.equal(dualStatus('spread'), '来源价差超限')
  assert.equal(dualStatus('constructor'), '等待核对')
})
