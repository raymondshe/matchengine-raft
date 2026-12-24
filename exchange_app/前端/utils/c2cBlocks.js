export const blockReasons = Object.freeze({
  payment: '收付款问题',
  communication: '沟通问题',
  terms: '未遵守约定',
  other: '其他原因'
})
export const validPeer = id => typeof id === 'string' && /^[A-Za-z0-9_.-]{1,64}$/.test(id)
const validRevision = value => typeof value === 'string' && /^(0|[1-9]\d*)$/.test(value)
export function validBlockEntry(row, peer) {
  if (!row || !validPeer(row.peer) || (peer && peer !== row.peer) || typeof row.nick !== 'string' ||
      !validRevision(row.revision) || typeof row.blocked !== 'boolean' || typeof row.detail !== 'string') return false
  if (row.revision === '0' ? row.changedMs !== null || row.blocked : !Number.isSafeInteger(row.changedMs) || row.changedMs <= 0) return false
  if (!row.blocked) return row.reason === null && row.detail === ''
  return Object.prototype.hasOwnProperty.call(blockReasons,row.reason) && (row.reason !== 'other' || !!row.detail.trim())
}
export function blockRequest(row, reason, detail = '') {
  if (!validBlockEntry(row)) throw Error('请重新核对交易对手')
  const body = { kind: 'c2c_set_block', peer: row.peer, expectedRevision: row.revision, blocked: !row.blocked }
  if (row.blocked) return body
  const note = detail.trim()
  if (!Object.prototype.hasOwnProperty.call(blockReasons,reason) || Array.from(note).length > 160 ||
      /[\u0000-\u001f\u007f-\u009f]/u.test(note) || (reason === 'other' && !note)) throw Error('请核对屏蔽原因和备注')
  body.reason = reason
  if (note) body.detail = note
  return body
}
export function matchesBlockChange(receipt, owner, body) {
  return !!receipt && receipt.owner === owner && receipt.peer === body.peer && receipt.blocked === body.blocked &&
    receipt.previousRevision === body.expectedRevision && validRevision(receipt.revision) &&
    (receipt.revision.length > body.expectedRevision.length || (receipt.revision.length === body.expectedRevision.length && receipt.revision > body.expectedRevision)) &&
    receipt.reason === (body.reason || null) && receipt.detail === (body.detail || '') &&
    Number.isSafeInteger(receipt.changedMs) && receipt.changedMs > 0
}

export function validMarketRestriction(row, viewer) {
  return !!row && (row.tradeRestriction === undefined || (!!viewer && ['mine','unavailable'].includes(row.tradeRestriction)))
}
