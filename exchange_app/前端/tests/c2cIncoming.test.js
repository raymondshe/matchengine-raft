import test from 'node:test'
import assert from 'node:assert/strict'
import {
  incomingCents,
  excessTerms,
  incomingTime,
  incomingReference,
  previewStatement,
  statementColumns,
  statementLimit
} from '../utils/c2cIncoming.js'

const time = '2026-11-22 12:00:01'
const created = Date.UTC(2026, 10, 22, 4) / 1000
const order = { fiat: '7.1', channel: 'bank', created }
const row = (id, changes = {}) =>
  Object.values({
    channel: '银行卡',
    id,
    amount: '7.10',
    currency: 'CNY',
    direction: '收入',
    state: '已到账',
    time,
    ...changes
  }).join(',')
const csv = (...rows) => [statementColumns.join(','), ...rows].join('\r\n')
const preview = (text) => previewStatement(text, order, created + 2)

test('本笔多付款须显式切换，跨通道、冲正和重复流水在两种模式下均不能误选', () => {
  const list=csv(row('EXACT'),row('MORE',{amount:'7.19'}),row('LESS',{amount:'7.09'}),
    row('DUP',{amount:'7.20'}),row('DUP',{amount:'7.20',state:'已冲正'}),row('WRONG',{amount:'8',channel:'微信'}))
  assert.deepEqual(preview(list).items.map(r=>r.reference),['EXACT'])
  assert.deepEqual(previewStatement(list,{...order,overpaid:true},created+2).items.map(r=>r.reference),['MORE'])
  assert.deepEqual(excessTerms('7.10','7.19'),{orderFiat:'7.1',excess:'0.09'})
  assert.deepEqual(excessTerms('92233720368.53','92233720368.54'),{orderFiat:'92233720368.53',excess:'0.01'})
  for (const n of ['7.10','7.09','7.101','']) assert.equal(excessTerms('7.1',n),null)
})

test('statement reference, exact cents and Beijing seconds match without float rounding', () => {
  assert.equal(incomingReference(' ａｂ－１９９／x_y.z:9 '), 'AB-199/X_Y.Z:9')
  for (const id of ['--', 'ab 123', 'X\tY', '中', 'A'.repeat(97)]) assert.equal(incomingReference(id), '')
  assert.equal(incomingCents('1000000000.01'), 100000000001)
  assert.equal(incomingCents('92233720368.54'), 9_223_372_036_854)
  assert.equal(incomingCents('92233720368.55'), null)
  for (const amount of ['', '0', '1e4', '7.101', '1,001.00', '-1']) assert.equal(incomingCents(amount), null)
  assert.equal(incomingTime(time), created + 1)
  for (const t of ['2026-02-30 12:00:01', '2026-11-22 24:00:00', '2026-11-22T12:00:01Z'])
    assert.ok(Number.isNaN(incomingTime(t)))
})
test('only exact incoming, posted, current-order, denominated rows are eligible', () => {
  const r = preview(
    csv(
      row('good'),
      row('other', { currency: 'USD' }),
      row('waiting', { state: '处理中' }),
      row('out', { direction: '支出' }),
      row('wrong', { channel: '微信支付' }),
      row('after', { time: '2026-11-22 12:00:03' }),
      row('before', { time: '2026-11-22 11:59:59' }),
      row('fee', { amount: '7.09' }),
      row('third', { amount: '7.101' }),
      row('future', { time: '2026-11-23 12:00:01' })
    )
  )
  assert.deepEqual(r, {
    total: 10,
    omitted: 9,
    items: [{ reference: 'GOOD', amount: '7.10', time, received: created + 1 }]
  })
})
test('a reversal or duplicate identifier suppresses the original even if only one row otherwise qualifies', () => {
  assert.deepEqual(
    preview(
      csv(
        row('AB1'),
        row('ａｂ１', { state: '已冲正' }),
        row('C-2'),
        row('c-2'),
        row('a3'),
        row('A3', { channel: '支付宝' })
      )
    ).items.map((r) => r.reference),
    ['A3']
  )
})
test('supports UTF-8 BOM, Excel-style quoting, unused columns and flexible column order', () => {
  const swapped =
    '\uFEFF备注,到账时间,状态,收支,币种,实收金额,流水号,通道\r\n"跨行\r\n备注,""测试""",' +
    time +
    ',posted,credit,cny,"7.10",A9,bank\r\n'
  const r = preview(swapped)
  assert.equal(r.items[0].reference, 'A9')
  assert.ok(!JSON.stringify(r).includes('备注'))
})
test('ambiguous headers, malformed quoting, column counts, and large inputs are rejected', () => {
  for (const value of [
    csv(row('A')).replace('流水号', '备注'),
    csv(row('A')).replace('通道', '流水号'),
    csv('"unterminated'),
    csv(row('A') + ',extra'),
    csv(row('A')).replace('A,', '"A"x,'),
    csv(row('A')).replace('A,', '\uFFFD,'),
    'x'.repeat(statementLimit + 1),
    '金'.repeat(statementLimit / 3 + 1),
    csv(...Array(1001).fill(row('A')))
  ])
    assert.throws(() => preview(value))
})

test('Android cancellation and unrelated Activity results restore the prior handler', async () => {
  const { androidStatementFile } = await import('../services/c2cStatementFile.js')
  let previousCalls = 0,
    launched = false
  const previous = () => {
    previousCalls++
  }
  const activity = { onActivityResult: previous }
  globalThis.plus = {
    android: {
      runtimeMainActivity: () => activity,
      newObject: () => ({}),
      invoke: (_obj, method) => {
        if (method === 'startActivityForResult') launched = true
      }
    }
  }
  try {
    const first = androidStatementFile()
    assert.ok(launched)
    await assert.rejects(androidStatementFile(), /已有/)
    activity.onActivityResult(12, 0, null)
    assert.equal(previousCalls, 1)
    activity.onActivityResult(0x4c37, 0, null)
    assert.equal(await first, null)
    assert.equal(activity.onActivityResult, previous)
    globalThis.plus.android.newObject = () => {
      throw Error('no picker')
    }
    await assert.rejects(androidStatementFile(), /系统文件选择器/)
    assert.equal(activity.onActivityResult, previous)
  } finally {
    delete globalThis.plus
  }
})

test('Android statement stream stops at the byte limit and closes on an oversized document', async () => {
  const { androidStatementFile } = await import('../services/c2cStatementFile.js')
  const activity = {},
    names = []
  const android = {
    runtimeMainActivity: () => activity,
    newObject: () => ({}),
    deleteObject() {},
    invoke: (_obj, name, ...args) => {
      names.push(name)
      if (
        name === 'getData' ||
        name === 'getContentResolver' ||
        name === 'newChannel' ||
        name === 'openInputStream'
      )
        return {}
      if (name === 'getScheme') return 'content'
      if (name === 'allocate') {
        assert.equal(args[0], statementLimit + 1)
        return {}
      }
      if (name === 'hasRemaining') return !names.includes('read')
      if (name === 'read' || name === 'position') return statementLimit + 1
    }
  }
  globalThis.plus = { android }
  try {
    const selecting = androidStatementFile()
    activity.onActivityResult(0x4c37, -1, {})
    await assert.rejects(selecting, /256 KB/)
    assert.equal(names.filter((x) => x === 'read').length, 1)
    assert.ok(names.includes('close') && !names.includes('decode'))
  } finally {
    delete globalThis.plus
  }
})
