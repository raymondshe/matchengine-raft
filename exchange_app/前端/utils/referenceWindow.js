const time = (x) => Number.isSafeInteger(x) && x >= 1000000000000 && x < 10000000000000
// serverTime is generated after the request started and before it arrived.
// Subtracting the full round trip gives a conservative upper bound on how
// long a displayed observation can still be used on a disconnected device.
export function referenceWindow(market, perp, elapsed) {
  const m = market?.mark,
    t = market?.serverTime
  if (!time(t) || !time(m?.atMs) || !Number.isFinite(elapsed) || elapsed < 0 || elapsed > 90000) return 0
  const valid = (q) =>
    q?.fresh === true &&
    typeof q.source === 'string' &&
    q.source === market.referenceFeed?.source &&
    q.atMs === m.atMs &&
    q.validUntilMs === m.atMs + 90000
  if (!valid(m) || m.atMs > t || (perp && !valid(market.index))) return 0
  return Math.max(0, Math.floor(m.validUntilMs - t - elapsed))
}
export function retiredReference(market) {
  if (!market?.mark?.fresh && !market?.index?.fresh) return market
  const off = (q) => (q ? { ...q, fresh: false } : q)
  return { ...market, mark: off(market.mark), index: off(market.index) }
}
