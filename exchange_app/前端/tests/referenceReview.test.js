import test from 'node:test'
import assert from 'node:assert/strict'
import { dualRules, dualSource } from '../../shared/security/dual-reference.js'
import { verifiedReview, symbols } from '../../shared/security/reference-review.js'
import { referenceWindow, retiredReference } from '../utils/referenceWindow.js'

const t = 1800000000123,
  owner = 'staff'
const q = { source: dualSource, fresh: true, atMs: t, validUntilMs: t + 90000, price: '10.02' }
const pair = {
  mark: q,
  index: { ...q, price: '10.03' },
  serverTime: t + 515,
  referenceFeed: { source: dualSource, status: 'ok' }
}
const rows = symbols.map((symbol) => ({
  symbol,
  atMs: t,
  receivedMs: t + 300,
  bitget: { atMs: t - 800, mark: '100', index: '100' },
  mexc: { atMs: t, mark: '100.2', index: '100.4' },
  markPpm: 2000,
  indexPpm: 4000,
  mark: '100.1',
  index: '100.2'
}))
function response() {
  const legacy = symbols.map((symbol) => ({ symbol, rows: 80, throughMs: t - 30000, cutoverMs: t - 9000 }))
  const source = dualSource
  return {
    owner,
    environment: 'platform',
    serverMs: t + 5000,
    boundMs: t + 800,
    source,
    target: source,
    blockers: [],
    state: 'bound',
    legacy,
    rules: dualRules,
    current: symbols.map((symbol) => ({ symbol, feed: { source, status: 'ok' } })),
    activation: {
      version: 1,
      environment: 'platform',
      source,
      boundMs: t + 800,
      quotes: structuredClone(rows),
      legacy: legacy.map((x) => ({ ...x, sha256: '1'.repeat(64) })),
      rules: dualRules
    }
  }
}
test('the browser ages the server window by the full round trip and retires the pair together', () => {
  assert.equal(referenceWindow(pair, true, 305), 89180)
  assert.equal(referenceWindow(pair, true, 89485), 0)
  assert.equal(referenceWindow(pair, true, -1), 0)
  const off = retiredReference(pair)
  assert.equal(off.mark.fresh, false)
  assert.equal(off.index.fresh, false)
  assert.equal(off.mark.price, q.price)
  assert.equal(pair.index.fresh, true)
  assert.equal(referenceWindow(off, true, 0), 0)
  assert.equal(referenceWindow({ ...pair, index: null }, true, 0), 0)
  assert.equal(referenceWindow({ ...pair, index: null }, false, 0), 89485)
  for (const bad of [{ source: 'other' }, { atMs: t + 1 }, { fresh: false }, { validUntilMs: t + 999999 }])
    assert.equal(referenceWindow({ ...pair, index: { ...q, ...bad } }, true, 0), 0)
  assert.equal(referenceWindow({ ...pair, serverTime: t - 1 }, true, 1), 0)
})
test('operator review recomputes both quotes without confusing first binding and current probe', () => {
  const r = response()
  assert.equal(verifiedReview(r, owner), true)
  assert.equal(verifiedReview(r, 'other'), false)
  assert.equal(verifiedReview({ ...r, activation: null }, owner), true)
  assert.equal(verifiedReview(r, owner, true), false)
  const preflight = { checkedMs: t + 5100, quotes: structuredClone(rows), healthy: true }
  assert.equal(verifiedReview({ ...r, preflight }, owner, true), true)
  preflight.quotes[0] = { symbol: 'BTC', status: 'unavailable' }
  assert.equal(verifiedReview({ ...r, preflight }, owner, true), false)
  preflight.healthy = false
  assert.equal(verifiedReview({ ...r, preflight }, owner, true), true)
  preflight.quotes[0].mark = '1'
  assert.equal(verifiedReview({ ...r, preflight }, owner, true), false)
})
test('historical source, symbols, limits, custody environment, times and raw values are checked', () => {
  for (const mutate of [
    (r) => r.activation.boundMs--,
    (r) => (r.activation.environment = 'c2c-sandbox'),
    (r) => (r.activation.quotes[3].symbol = 'BTC'),
    (r) => r.activation.quotes.pop(),
    (r) => (r.activation.quotes[0].mark = '100.10000001'),
    (r) => r.activation.quotes[1].indexPpm--,
    (r) => (r.activation.quotes[1].receivedMs = t + 9999),
    (r) => (r.activation.quotes[2].mexc.index = '200'),
    (r) => (r.activation.quotes[1].bitget.atMs = t - 6000),
    (r) => r.legacy[0].rows++,
    (r) => (r.activation.legacy[1].sha256 = ''),
    (r) => (r.current[1].feed.source = 'wrong'),
    (r) => (r.activation.rules = { ...dualRules, maxLagMs: 222222 }),
    (r) => (r.blockers = ['orders']),
    (r) => {
      r.boundMs = t + 18000
      r.activation.boundMs = r.boundMs
      r.serverMs = t + 18000
    }
  ]) {
    const v = response()
    mutate(v)
    assert.equal(verifiedReview(v, owner), false)
  }
})
test('default source stays distinct when a candidate passes preflight', () => {
  const r = response()
  r.activation = null
  r.boundMs = null
  r.source = 'usd-m-premium-index'
  r.state = 'eligible'
  r.current.forEach((v) => (v.feed = { source: r.source, status: 'restricted' }))
  r.preflight = { checkedMs: t + 5000, quotes: rows, healthy: true }
  assert.ok(verifiedReview(r, owner, true))
  r.blockers = ['quotes']
  assert.equal(verifiedReview(r, owner, true), false)
  r.state = 'blocked'
  assert.ok(verifiedReview(r, owner, true))
  r.blockers = ['unknown']
  assert.equal(verifiedReview(r, owner, true), false)
})
