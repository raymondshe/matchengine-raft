import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import { batchVerifier, leverageCommand } from '../../shared/security/leverage-batch.js'
const owner = 'trader',
  time = 1800000000123
const spec = { target: 5, release: true, symbol: 'SOL', side: 'all', contracts: [] }
const id = (i) => '12345678-0000-4200-8000-00000000000' + i
const checkers = [batchVerifier(), batchVerifier(Decimal)]
function quote() {
  const common = { quantity: '1', entry: '100', target: 5 }
  return {
    serverMs: time + 50,
    stamp: 'a'.repeat(64),
    terms: {
      owner,
      id: id(0),
      kind: 'leverage_batch',
      request: { ...spec },
      quotedMs: time,
      expiresMs: time + 60000,
      mark: '100',
      markAt: time - 1000,
      freeBefore: '0',
      freeAfter: '20',
      missing: '0',
      remove: '30',
      add: '10',
      skipped: [{ contract: 'third', side: 'long', previous: 5, quantity: '1', entry: '100', margin: '20' }],
      lines: [
        {
          ...common,
          contract: 'short',
          side: 'short',
          previous: 2,
          release: true,
          direction: 'remove',
          amount: '30',
          marginBefore: '50',
          marginAfter: '20',
          triggerBefore: '149.25373135',
          triggerAfter: '119.40298508'
        },
        {
          ...common,
          contract: 'long',
          side: 'long',
          previous: 10,
          release: false,
          direction: 'add',
          amount: '10',
          marginBefore: '10',
          marginAfter: '20',
          triggerBefore: '90.4522613',
          triggerAfter: '80.40201005'
        }
      ]
    }
  }
}
function receipt() {
  const t = quote().terms
  return {
    ...t,
    createdMs: time + 1000,
    seq: '1',
    lines: t.lines.map((x, i) => ({
      ...x,
      id: id(i + 1),
      seq: String(i + 1),
      createdMs: time + 900,
      owner,
      asset: 'USDT',
      state: 'adjusted',
      symbol: 'SOL',
      mark: t.mark,
      markAt: t.markAt,
      freeBefore: i ? '30' : '0',
      freeAfter: i ? '20' : '30',
      movement: String(i + 1)
    }))
  }
}
test('多空批次从零可用先取回再追加，两个运行环境独立复算强平价与回执', () => {
  const q = quote(),
    r = receipt()
  for (const c of checkers) {
    assert.ok(c.preview(q, owner, spec))
    assert.ok(c.receipt(r, owner, q.terms))
    assert.equal(c.receipt(r, 'other'), false)
  }
  assert.deepEqual(leverageCommand(q), {
    kind: 'leverage_batch',
    request: spec,
    id: id(0),
    symbol: 'SOL',
    stamp: q.stamp,
    quotedMs: time
  })
})
test('拒绝过期、换方向、重复、低于一个最小单位或改动强平边界的试算', () => {
  for (const change of [
    (q) => (q.serverMs += 60000),
    (q) => (q.terms.markAt -= 90000),
    (q) => (q.terms.request.side = 'long'),
    (q) => (q.terms.request.release = false),
    (q) => (q.terms.skipped[0].contract = 'short'),
    (q) => q.terms.lines.reverse(),
    (q) => (q.terms.lines[0].triggerAfter = '119.40298507'),
    (q) => (q.terms.lines[1].triggerBefore = '90.45226131'),
    (q) => (q.terms.lines[0].amount = '30.000000001'),
    (q) => (q.terms.mark = '100.01'),
    (q) => (q.terms.freeAfter = '20.00000001'),
    (q) => (q.terms.remove = '30.01'),
    (q) => (q.terms.lines[1].marginAfter = '19.99999999'),
    (q) => (q.terms.lines[1].entry = '0'),
    (q) => (q.stamp = null)
  ]) {
    const q = quote()
    change(q)
    for (const c of checkers) assert.equal(c.preview(q, owner, spec), false, String(change))
  }
})
test('逐笔可用余额须衔接，不得重用回执或混入其他仓位', () => {
  for (const change of [
    (r) => (r.lines[1].id = id(1)),
    (r) => (r.lines[1].freeBefore = '0'),
    (r) => (r.lines[1].movement = null),
    (r) => (r.lines[0].markAt -= 1),
    (r) => (r.lines[1].owner = 'other'),
    (r) => (r.lines[0].contract = 'replacement'),
    (r) => (r.id = id(4)),
    (r) => (r.lines[1].createdMs = time + 2000),
    (r) => (r.skipped[0].quantity = '2')
  ]) {
    const r = receipt()
    change(r)
    for (const c of checkers) assert.equal(c.receipt(r, owner, quote().terms), false, String(change))
  }
})
test('不够追加只展示缺口，不能携带可提交的凭证', () => {
  const q = quote(),
    t = q.terms
  t.lines.shift()
  t.skipped = []
  t.remove = '0'
  t.freeAfter = null
  t.missing = '10'
  q.stamp = null
  t.request.contracts = ['long']
  for (const c of checkers) {
    assert.ok(c.preview(q, owner, t.request))
    assert.equal(c.preview({ ...q, stamp: 'a'.repeat(64) }, owner, t.request), false)
    assert.equal(c.preview(q, owner, spec), false)
  }
})
test('全部仓位与自选分页不得跨账户，持仓按原币精度显示', () => {
  const data = { owner, symbol: 'SOL', side: 'long', next: '11', items: quote().terms.skipped }
  for (const c of checkers) {
    assert.ok(c.lots(data, owner, 'SOL', 'long'))
    assert.equal(c.lots(data, owner, 'SOL', 'short'), false)
    assert.equal(c.lots(data, 'other', 'SOL', 'long'), false)
    assert.equal(c.lots({ ...data, next: 'aaa' }, owner, 'SOL', 'long'), false)
  }
})
