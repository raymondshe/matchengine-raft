export const rollStates = {
  off: '未开启',
  enabled: '已开启',
  limit: '额度已用完',
  device: '需重新授权',
  ended: '授权已结束'
}
export const rollReasons = {
  manual: '本次复投',
  applied: '自动复投',
  personal: '个人持仓达到上限',
  capacity: '本期剩余额度不足',
  limit: '本次授权额度用完',
  paused: '产品暂停申购',
  restricted: '账户操作受限',
  device: '设备授权已失效',
  asset: '资产暂停转入'
}
export const rollNote =
  '只复投本产品自动结算的奖励。可用额度不足时按剩余额度投入，其余留在现货。主动领取、申购、赎回和到期发放的奖励留在现货。'
export const rollExpiry =
  '全部赎回、本期到期或设备授权变化后失效。暂停申购或账户受限期间不执行，恢复后按剩余额度继续。'
const assets = ['USDT', 'BTC', 'ETH', 'SOL', 'BNB']
const uuid = (s) => typeof s === 'string' && /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/.test(s)
const id = (s) => s === null || uuid(s)
const seq = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const older = (s, b) => s.length < b.length || (s.length === b.length && s < b)
const time = (t) => Number.isSafeInteger(t) && t > 0
const money = (s) => typeof s === 'string' && /^(0|[1-9]\d{0,10})(?:\.\d{0,7}[1-9])?$/.test(s)
const has = (values, key) => typeof key === 'string' && Object.prototype.hasOwnProperty.call(values, key)
const safe =
  (fn) =>
  (...args) => {
    try {
      return fn(...args) === true
    } catch {
      return false
    }
  }
export function earnRollModel(Decimal) {
  const atom = (v) => {
    if (!money(v)) throw Error('活期金额无效')
    const [w, d = ''] = v.split('.')
    const n = w + d.padEnd(8, '0')
    return Decimal ? new Decimal(n) : BigInt(n)
  }
  const le = (a, b) => (Decimal ? atom(a).lte(atom(b)) : atom(a) <= atom(b))
  const add = (a, b, sum) => (Decimal ? atom(a).plus(atom(b)).eq(atom(sum)) : atom(a) + atom(b) === atom(sum))
  const overview = safe((p) => {
    const r = p.roll
    if (r === undefined) return true
    if (
      !id(r.id) ||
      !has(rollStates, r.state) ||
      (!seq(r.latest) && r.latest !== '0') ||
      !add(r.used, r.left, r.limit) ||
      !le(r.limit, p.personal)
    )
      return false
    if (r.state === 'off') return r.limit === '0'
    if (!r.id || r.latest === '0' || r.limit === '0') return false
    if (r.state === 'enabled') return r.left !== '0' && p.position.principal !== '0' && p.state !== 'settling'
    return r.state !== 'limit' || r.left === '0'
  })
  const entry = safe((r) => {
    if (r.roll === undefined) return true
    const x = r.roll
    if (
      !has(rollReasons, x.reason) ||
      !['collect', 'reward'].includes(r.state) ||
      r.account !== 'spot' ||
      r.reward !== r.amount ||
      r.reward === '0' ||
      !add(x.amount, x.spot, r.reward) ||
      (r.state === 'collect') !== (x.reason === 'manual') ||
      !seq(r.rewardCredit)
    )
      return false
    if (
      (x.reason === 'applied' && x.spot !== '0') ||
      (['device', 'paused', 'restricted', 'asset'].includes(x.reason) && x.amount !== '0')
    )
      return false
    if (x.amount === '0')
      return !['manual', 'applied'].includes(x.reason) && r.debit === null && r.credit === null
    return (
      seq(r.debit) &&
      seq(r.credit) &&
      older(r.rewardCredit, r.debit) &&
      older(r.debit, r.credit) &&
      (r.principalAfter === undefined || le(x.amount, r.principalAfter))
    )
  })
  const rule = safe((r, owner) => {
    if (
      !r ||
      r.state !== 'auto' ||
      !uuid(r.id) ||
      !id(r.previous) ||
      r.id === r.previous ||
      !uuid(r.product) ||
      !owner ||
      owner !== r.owner ||
      !seq(r.seq) ||
      !seq(r.latest) ||
      !time(r.revision) ||
      !time(r.created) ||
      !time(r.ends) ||
      r.created >= r.ends ||
      !assets.includes(r.asset) ||
      !money(r.limit) ||
      r.enabled !== (r.limit !== '0')
    )
      return false
    return r.used === undefined || le(r.used, r.limit)
  })
  const history = safe((r, scope, owner, uid, product, before) => {
    if (
      !['platform', 'mine'].includes(scope) ||
      !owner ||
      r.scope !== scope ||
      r.owner !== owner ||
      !Array.isArray(r.items) ||
      r.items.length > 20
    )
      return false
    let prev = before
    for (const x of r.items) {
      if (
        !rule(x, scope === 'mine' ? owner : uid || x.owner) ||
        x.used === undefined ||
        (product && x.product !== product) ||
        (prev && !older(x.seq, prev))
      )
        return false
      prev = x.seq
    }
    return r.next === null || (r.items.length === 20 && r.next === prev)
  })
  return { overview, entry, rule, history }
}
