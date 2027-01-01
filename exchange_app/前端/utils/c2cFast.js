export const fastActions = { fast_release: '快速收币', fast_cancel: '快速取消' }
export const isFastAction = (action) => action === 'fast_release' || action === 'fast_cancel'
export function orderTopup(offer, owner) {
  const q = offer?.topup,
    terms = offer?.terms
  if (
    !q ||
    offer.available ||
    !terms ||
    !owner ||
    terms.merchant !== owner ||
    !isFastAction(terms.action) ||
    q.kind !== 'merchant_bond_topup' ||
    JSON.stringify(q.forOrder) !== JSON.stringify(terms) ||
    q.expectedPosted !== terms.bond ||
    !amount.test(q.expectedPosted) ||
    !amount.test(q.expectedRequired) ||
    typeof q.quantity !== 'string' ||
    !/^(?:0|[1-9]\d*)(?:\.\d{1,6})?$/.test(q.quantity) ||
    /^0(?:\.0*)?$/.test(q.quantity)
  )
    return null
  return {
    kind: 'merchant_bond_topup',
    forOrder: terms,
    quantity: q.quantity,
    expectedPosted: q.expectedPosted,
    expectedRequired: q.expectedRequired
  }
}
export const fastStates = {
  held: '三天保障中',
  review: '售后复核中',
  restricted: '账户受限，继续保留',
  released: '担保已解除',
  compensated: '已全额赔付'
}
const amount = /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/
const seq = /^[1-9]\d*$/
export function fastApproval(body) {
  const t = body?.terms
  if (
    !t ||
    !isFastAction(t.action) ||
    body.kind !== 'c2c_fast_settle' ||
    !body.id ||
    t.order !== body.id ||
    !seq.test(t.review) ||
    !t.merchant ||
    !t.party ||
    t.merchant === t.party ||
    !['bank', 'wechat', 'alipay'].includes(t.channel) ||
    ![t.quantity, t.fiat, t.bond].every(
      (x) => typeof x === 'string' && amount.test(x) && !/^0(?:\.0*)?$/.test(x)
    ) ||
    t.holdMs !== 259200000 ||
    t.capPercent !== 80 ||
    !Number.isSafeInteger(t.replyDueMs) ||
    t.replyDueMs < 1 ||
    body.confirmed !== true
  )
    throw Error('请刷新本单的保证金条款')
  if (
    t.action === 'fast_release'
      ? !(seq.test(body.evidence) && body.shareProof === true)
      : body.shareProof !== undefined || body.evidence !== undefined
  )
    throw Error('请核对本单付款凭证及共享授权')
  return {
    review: t.review,
    merchant: t.merchant,
    party: t.party,
    quantity: t.quantity,
    fiat: t.fiat,
    channel: t.channel,
    replyDueMs: t.replyDueMs,
    proof: body.evidence || null
  }
}
export function matchesFastReceipt(ack, entry, owner) {
  const r = ack?.fastGuarantee,
    t = entry.fast
  return (
    !!r &&
    !!t &&
    ack.id === entry.target &&
    r.order === entry.target &&
    r.review === t.review &&
    owner === t.merchant &&
    r.merchant === owner &&
    r.party === t.party &&
    r.action === entry.action &&
    r.quantity === t.quantity &&
    r.fiat === t.fiat &&
    r.channel === t.channel &&
    r.proof === t.proof &&
    (t.proof ? /^[a-f0-9]{64}$/.test(r.proofDigest) : r.proofDigest === null) &&
    seq.test(r.event) &&
    Number.isSafeInteger(r.startedMs) &&
    r.startedMs >= t.replyDueMs &&
    r.dueMs - r.startedMs === 259200000 &&
    r.state === 'held' &&
    r.held === t.quantity &&
    r.paid === '0' &&
    r.endedMs === null &&
    /^[a-f0-9]{64}$/.test(r.termsDigest)
  )
}
