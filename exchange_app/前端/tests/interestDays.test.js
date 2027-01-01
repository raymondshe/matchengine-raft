import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import {
  interestDays,
  dayQuery,
  elapsedLabel,
  localDay,
  timeLabel
} from '../../shared/security/interest-days.js'

const S = 100000000n,
  den = 3153600000n
const amount = (n) =>
  String(n / S) +
  (n % S
    ? '.' +
      String(n % S)
        .padStart(8, '0')
        .replace(/0+$/, '')
    : '')
const q = { owner: 'example', symbol: 'ETH', asset: 'USDT', zone: 'Beijing', days: 2, end: '2026-01-02' }
const t0 = Date.parse('2025-12-31T16:00:00Z') / 1000
const now = t0 + 86400 + 7200
const principal = 80n * S
const snap = now + '.' + 'e'.repeat(64)
const id = '2f6a3119-74f8-450f-8d52-c68b627c617d'
function setup() {
  const first = principal * 6n * 86400n
  const posted = first + principal * 6n * 3600n
  const total = posted + principal * 6n * 3600n
  const pay = S / 1000n
  const a = { principal: '80', due: '0', carry: 0, pending: '0' }
  const b = {
    principal: '80',
    due: amount(first / den),
    pending: amount(first / den),
    carry: Number(first % den)
  }
  const partial = {
    principal: '80',
    due: amount(posted / den - pay),
    pending: '0',
    carry: Number(posted % den)
  }
  const c = {
    principal: '80',
    due: amount(total / den - pay),
    pending: amount(total / den - posted / den),
    carry: Number(total % den)
  }
  const common = { borrowed: '0', repaid: '0' }
  const totals = {
    ...common,
    paid: amount(pay),
    booked: amount(posted / den),
    accrued: amount(total / den),
    seconds: 93600,
    count: 1
  }
  const yesterday = {
    ...common,
    seconds: 86400,
    count: 0,
    date: '2026-01-01',
    from: t0,
    until: t0 + 86400,
    open: a,
    close: b,
    accrued: amount(first / den),
    paid: '0',
    booked: '0'
  }
  const today = {
    ...common,
    seconds: 7200,
    count: 1,
    date: q.end,
    from: t0 + 86400,
    until: now,
    open: b,
    close: c,
    accrued: amount(total / den - first / den),
    paid: amount(pay),
    booked: amount(posted / den)
  }
  const base = {
    scope: { ...q, start: yesterday.date, asOf: now },
    annualPercent: 6,
    since: null,
    snapshot: snap,
    totals,
    rows: [today, yesterday],
    focus: null,
    after: null,
    next: null,
    items: []
  }
  const row = {
    id,
    seq: '9007199254740995',
    created: now - 3600,
    action: 'repay',
    source: 'manual',
    from: today.from,
    at: now - 3600,
    principal: '80',
    carryIn: b.carry,
    accrued: amount(posted / den - first / den),
    paid: amount(pay),
    booked: amount(posted / den),
    change: '0',
    balance: partial
  }
  const detail = structuredClone({
    ...base,
    totals: { ...today },
    focus: q.end,
    rows: [{ ...today, tail: { from: now - 3600, carryIn: partial.carry, accrued: c.pending } }],
    items: [row]
  })
  return { base, detail }
}
test('dates and queries preserve original owner, time zone and pinned scope', () => {
  assert.equal(localDay(t0, 'UTC'), '2025-12-31')
  assert.equal(timeLabel(t0, 'Beijing'), '2026-01-01 00:00:00')
  assert.equal(elapsedLabel(86400), '24:00:00')
  const q2 = { ...q, owner: 'customer&symbol=BTC', end: '' }
  const read = (...args) => new URL(dayQuery(...args), 'https://example.invalid').searchParams
  assert.equal(read(q2).has('uid'), false)
  const params = read(q2, setup().base, q.end, '99', true)
  assert.equal(params.get('uid'), q2.owner)
  assert.equal(params.get('scope'), 'platform')
  assert.equal(params.get('end'), q.end)
  assert.equal(params.get('snapshot'), snap)
  assert.equal(params.get('after'), '99')
})
for (const [name, m] of [
  ['mobile', interestDays(Decimal.clone({ precision: 70 }))],
  ['desk', interestDays()]
]) {
  test(name + ' verifies cross-midnight carry, partial interest payment and final unbooked interval', () => {
    const { base, detail } = setup()
    assert.ok(m.valid(base, q))
    assert.ok(m.detail(detail, base, q.end))
    assert.notEqual(base.totals.booked, base.rows[0].accrued)
    const original = structuredClone(base)
    for (const patch of [
      { owner: 'x' },
      { asset: 'ETH' },
      { symbol: 'SOL' },
      { zone: 'UTC' },
      { end: '2026-01-01' },
      { days: 1 }
    ])
      assert.equal(m.valid(base, { ...q, ...patch }), false)
    for (const change of [
      (b) => b.rows[1].close.carry++,
      (b) => b.rows[1].open.carry++,
      (b) => b.rows[1].until--,
      (b) => (b.rows[0].open.pending = '0'),
      (b) => (b.rows[1].date = '2025-12-31'),
      (b) => b.rows[1].seconds--,
      (b) => (b.totals.paid = '0.00100001'),
      (b) => (b.rows[0].close.due = '0'),
      (b) => (b.rows[0].booked = b.rows[0].accrued),
      (b) => (b.snapshot = 'bad')
    ]) {
      const bad = structuredClone(original)
      change(bad)
      assert.equal(m.valid(bad, q), false, String(change))
    }
  })
  test(name + ' rejects altered or unrelated receipt and missing event page', () => {
    const { base, detail } = setup()
    for (const patch of [
      { carryIn: 0 },
      { paid: '0' },
      { change: '1' },
      { change: '-1' },
      { booked: '0.1' },
      { seq: 3 },
      { at: now - 3601 },
      { action: 'borrow' },
      { from: now - 2 },
      { principal: '80.00000001' }
    ]) {
      const bad = structuredClone(detail)
      Object.assign(bad.items[0], patch)
      assert.equal(m.detail(bad, base, q.end), false, JSON.stringify(patch))
    }
    for (const change of [
      (d) => (d.items = []),
      (d) => d.rows[0].tail.carryIn++,
      (d) => (d.rows[0].tail.accrued = '0'),
      (d) => (d.scope.owner = 'other'),
      (d) => (d.next = '99'),
      (d) => (d.after = '1'),
      (d) => (d.snapshot = now + '.' + 'a'.repeat(64))
    ]) {
      const bad = structuredClone(detail)
      change(bad)
      assert.equal(m.detail(bad, base, q.end), false, String(change))
    }
  })
  test(name + ' legacy loan shows only the supported interval and never inserts synthetic charges', () => {
    const { base } = setup()
    base.since = t0 + 86400
    base.rows.pop()
    base.totals = { ...base.rows[0] }
    assert.ok(m.valid(base, q))
    base.since++
    assert.equal(m.valid(base, q), false)
  })
}
