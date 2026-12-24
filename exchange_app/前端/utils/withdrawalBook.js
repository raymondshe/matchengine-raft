import { payoutAddress } from './withdrawal.js'

export const addressActions = {
  add: '新增地址',
  edit: '修改地址',
  remove: '移除地址',
  settings: '白名单设置'
}
export const lockChoices = [0, 24, 48, 72]
export const scopeLabel = (v) => (v === '*' ? '该网络全部币种' : v)
export function validBookPolicy(p) {
  return (
    p &&
    typeof p.enabled === 'boolean' &&
    Number.isSafeInteger(p.revision) &&
    p.revision >= 0 &&
    lockChoices.includes(p.lockHours) &&
    (p.enabled || p.lockHours === 0) &&
    Number.isSafeInteger(p.holdUntil) &&
    p.holdUntil >= 0
  )
}
export function bookTerms(revision, action, draft, regtest = false) {
  if (!Number.isSafeInteger(revision) || revision < 0 || !Object.prototype.hasOwnProperty.call(addressActions, action))
    throw Error('请先刷新地址簿')
  const base = { revision, action }
  if (action === 'settings') {
    if (typeof draft.enabled !== 'boolean' || !lockChoices.includes(draft.lockHours))
      throw Error('请选择白名单的锁定时长')
    return { ...base, enabled: draft.enabled, lockHours: draft.enabled ? draft.lockHours : 0 }
  }
  if (action !== 'add') {
    if (!draft.id) throw Error('请重新选择地址')
    base.id = draft.id
  }
  if (action === 'remove') return base
  const label = String(draft.label || '').trim()
  if (!label || [...label].length > 40 || /[\u0000-\u001f\u007f]/.test(label))
    throw Error('请输入 1 至 40 个字符的地址备注')
  const address = payoutAddress(draft.address, draft.network, regtest)
  return {
    ...base,
    entry: { network: draft.network, asset: draft.asset, address, label, listed: !!draft.listed }
  }
}
export function usableAt(item, policy) {
  return policy?.enabled && item?.listed && Number.isSafeInteger(item.listedAt)
    ? item.listedAt + policy.lockHours * 3600
    : 0
}
export function matchesBookReceipt(r, owner, nonce, terms) {
  if (
    !r ||
    r.owner !== owner ||
    r.operation !== nonce ||
    r.action !== terms.action ||
    !validBookPolicy(r.policy) ||
    r.policy.revision !== terms.revision + 1
  )
    return false
  if (terms.action === 'settings')
    return r.entry === null && r.policy.enabled === terms.enabled && r.policy.lockHours === terms.lockHours
  const e = r.entry
  if (!e?.id || (terms.id && e.id !== terms.id)) return false
  if (terms.action === 'remove') return e.removed === true
  const f = terms.entry
  return (
    e.removed === false &&
    ['asset', 'network', 'label', 'listed'].every((k) => e[k] === f[k]) &&
    e.address === (['ERC20', 'BSC'].includes(f.network) ? f.address.toLowerCase() : f.address)
  )
}
