import Decimal from 'decimal.js'
const D = Decimal.clone({ precision: 65 })
export const inviteMarkets = { spot: '现货', margin: '逐仓', perp: '永续' }
export const inviteAssets = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
export const inviteStates = {
  credited: '已到账',
  dust: '低于入账精度',
  zero: '比例为零',
  excluded: '未满足条件'
}
export const validCode = (x) => typeof x === 'string' && /^XL[0-9A-F]{12}$/.test(x)
const pct = (x, max = 10) => Number.isInteger(x) && x >= 0 && x <= max
const count = (x) => Number.isSafeInteger(x) && x >= 0
const time = (x) => count(x) && x > 0
const uid = (x) => typeof x === 'string' && /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/.test(x)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,29})(\.\d{1,8})?$/.test(x)
export const validShares = (r) => validCode(r?.code) && pct(r.spot) && pct(r.perp)
export const inviteRate = (x) => (money(x) ? (new D(x).gte(5) ? 20 : new D(x).gte('0.5') ? 15 : 10) : null)
export function shareAmount(net, rate) {
  if (!money(net) || !pct(rate, 20)) return null
  return new D(net).times(rate).div(100).toDP(8, D.ROUND_DOWN).toFixed()
}
export function inviteLabel(x) {
  return x.state === 'credited'
    ? '好友返费 +' + x.amount + ' ' + x.asset
    : '好友返费 · ' + inviteStates[x.state]
}
// Only share a link to this H5 installation, never an app webview, API host, current query or nonce.
export function inviteLink(origin, code) {
  return validCode(code) &&
    typeof origin === 'string' &&
    /^https?:\/\/(?:[\w.-]+|\[[0-9a-f:]+\])(?::\d{1,5})?$/i.test(origin)
    ? origin + '/#/pages/platform/index?screen=invite&code=' + code
    : ''
}
function validFriend(x, net) {
  if (!uid(x?.id) || !pct(x.pct) || !money(x.amount) || !money(net) || !inviteAssets.includes(x.asset))
    return false
  if (x.state === 'excluded') return x.amount === '0'
  const share = shareAmount(net, x.pct)
  return share === x.amount && x.state === (x.pct === 0 ? 'zero' : share === '0' ? 'dust' : 'credited')
}
export function validInviteEffect(f) {
  const v = f?.vip?.amount ?? '0',
    x = f?.xlan?.refund ?? '0'
  return (
    !!f?.invite &&
    f.invite.asset === f.asset &&
    f.bnbDiscount?.state !== 'pending' &&
    money(f.paid) &&
    money(x) &&
    money(v) &&
    validFriend(f.invite, new D(f.paid).minus(x).minus(v).toFixed())
  )
}
function validItem(x, s, q) {
  if (!validCode(x?.code) || !time(x.atMs) || (q.code && q.code !== x.code) || 'owner' in x || 'guest' in x)
    return false
  if (q.view === 'links')
    return (
      validShares(x) &&
      count(x.joined) &&
      count(x.traded) &&
      x.traded <= x.joined &&
      (x.retiredMs === null || time(x.retiredMs)) &&
      (!q.active || String(x.retiredMs === null) === q.active)
    )
  if (
    !uid(x.id) ||
    x.wallet !== 'funding' ||
    !Object.prototype.hasOwnProperty.call(inviteMarkets, x.market) ||
    !inviteAssets.includes(x.asset) ||
    x.created !== Math.floor(x.atMs / 1000) ||
    !money(x.amount) ||
    (x.state === 'credited' ? !seq(x.movement) : x.movement !== null) ||
    ['market', 'asset', 'id', 'direction'].some((k) => q[k] && q[k] !== x[k])
  )
    return false
  if (x.direction === 'friend')
    return (
      validFriend(x, x.basis) &&
      uid(x.order) &&
      seq(x.fill) &&
      inviteAssets.slice(1).includes(x.symbol) &&
      s.binding?.code === x.code &&
      x.pct === s.binding[x.market === 'perp' ? 'perp' : 'spot']
    )
  return (
    x.direction === 'inviter' &&
    pct(x.pct, 20) &&
    x.pct > 0 &&
    new D(x.amount).gt(0) &&
    x.state === 'credited' &&
    !['order', 'fill', 'basis', 'symbol', 'paid', 'share', 'xlan', 'email'].some((k) => k in x)
  )
}
export function validInvitePage(r, owner, q) {
  const s = r?.summary,
    p = r?.policy
  return (
    uid(owner) &&
    r?.owner === owner &&
    r.actor === owner &&
    r.scope === 'mine' &&
    r.view === q.view &&
    time(r.serverMs) &&
    p?.version === 1 &&
    typeof p.active === 'boolean' &&
    (p.revision === '0' ? !p.active && p.atMs === 0 : seq(p.revision) && time(p.atMs)) &&
    (p.afterFill === '0' || seq(p.afterFill)) &&
    s?.limit === 20 &&
    count(s.live) &&
    s.live <= s.limit &&
    count(s.links) &&
    s.live <= s.links &&
    count(s.joined) &&
    money(s.balance) &&
    s.rate === inviteRate(s.balance) &&
    (s.binding === null || (validShares(s.binding) && time(s.binding.atMs))) &&
    Array.isArray(s.totals) &&
    new Set(s.totals.map((x) => x?.asset)).size === s.totals.length &&
    s.totals.every((t) => inviteAssets.includes(t?.asset) && money(t.inviter) && money(t.friend)) &&
    (r.next === null || (seq(r.next) && (!q.before || new D(q.before).gt(r.next)))) &&
    Array.isArray(r.items) &&
    r.items.length <= q.limit &&
    new Set(r.items.map((x) => (q.view === 'links' ? x?.code : x?.id))).size === r.items.length &&
    r.items.every((x) => validItem(x, s, q))
  )
}
export function validPending(p, owner) {
  const b = p?.body
  return (
    uid(owner) &&
    owner === p?.owner &&
    typeof p.key === 'string' &&
    typeof p.nonce === 'string' &&
    /^[-A-Za-z0-9_:.]{12,96}$/.test(p.nonce) &&
    (b?.kind === 'invite_create'
      ? Object.keys(b).length === 4 && pct(b.spot) && pct(b.perp) && seq(b.expected)
      : b?.kind === 'invite_retire' && Object.keys(b).length === 2 && validCode(b.code))
  )
}
export function validAck(x, p) {
  return (
    validPending(p, p?.owner) &&
    x?.owner === p.owner &&
    x.kind === p.body.kind &&
    validCode(x.code) &&
    time(x.atMs) &&
    (!p.body.code || p.body.code === x.code)
  )
}
export function inviteTransferSource(page, owner, reference, asset) {
  if (
    !uid(reference) ||
    !validInvitePage(page, owner, { view: 'credits', limit: 1, id: reference, asset }) ||
    page.items.length !== 1 ||
    page.next !== null
  )
    return null
  const x = page.items[0]
  return x.state === 'credited' && x.movement && x.asset === asset
    ? { id: x.id, asset, amount: x.amount, movement: x.movement, direction: x.direction }
    : null
}
