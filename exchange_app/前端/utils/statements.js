export function validStatement(r) {
  if (
    !r ||
    !/^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/.test(r.id) ||
    ![undefined, 'UTC', 'UTC+8'].includes(r.terms?.zone) ||
    !['ledger', 'trades'].includes(r.terms?.kind) ||
    !['generating', 'ready', 'expired', 'failed'].includes(r.state) ||
    ![r.terms.startDate, r.terms.endDate].every((s) => /^\d{4}-\d\d-\d\d$/.test(s)) ||
    ![r.rows, r.bytes].every((n) => typeof n === 'string' && /^(0|[1-9]\d*)$/.test(n))
  )
    return false
  return (
    r.filename === ['exchange', r.terms.kind, r.terms.startDate, r.terms.endDate, r.id].join('-') + '.csv' &&
    (r.state !== 'ready' || (r.bytes !== '0' && Number.isSafeInteger(r.expiresMs)))
  )
}
export function matchesTerms(actual, expected) {
  return (
    !!actual &&
    !!expected &&
    (actual.zone ?? 'UTC+8') === (expected.zone ?? 'UTC+8') &&
    ['kind', 'account', 'asset', 'startDate', 'endDate', 'notifyEmail'].every(
      (key) => actual[key] === expected[key]
    )
  )
}
