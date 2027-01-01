import Decimal from 'decimal.js'
import {xlanMarketMode} from './xlanRules.js'

const D = Decimal.clone({ precision: 65 })
const windowMs = 30 * 86400000
const digits = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,29})(\.\d{1,8})?$/.test(x)
const positive = (x) => digits(x) && new D(x).gt(0)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const id = (x) => typeof x === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(x)
const time = (x) => Number.isSafeInteger(x) && x > 0
const assets = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
export const vipStates = {
  pending: '等待 BNB 结算',
  credited: '已返费',
  dust: '低于入账精度',
  counted: '已计成交额'
}
export const vipMarkets = { all: '全部', spot: '现货', margin: '逐仓', perp: '永续' }
export const vipLevels = [
  ['0', '0', '0', 0],
  ['1000', '5000', '0.05', 5],
  ['10000', '50000', '0.5', 8],
  ['100000', '500000', '5', 12],
  ['1000000', '5000000', '50', 16],
  ['5000000', '25000000', '250', 20]
].map(([spot, perp, xlan, percent], level) => ({ level, spot, perp, xlan, percent }))
export function vipLevel(p) {
  if (!p || ![p.xlan, p.spot, p.perp].every(digits)) return -1
  let tier = 0
  for (const l of vipLevels)
    if (new D(p.xlan).gte(l.xlan) && (new D(p.spot).gte(l.spot) || new D(p.perp).gte(l.perp))) tier = l.level
  return tier
}
export function vipMarket(r) {
  return r.wallet === 'futures' ? 'perp' : r.wallet === 'spot' ? 'spot' : 'margin'
}
export function vipProgress(p) {
  const n = vipLevels[p.level + 1]
  if (!n) return []
  return ['spot', 'perp', 'xlan'].map((k, i) => {
    const current = new D(p[k]),
      goal = new D(n[k])
    return {
      key: k,
      label: ['现货和逐仓', '永续合约', 'XLAN 持有量'][i],
      unit: i === 2 ? 'XLAN' : 'USDT',
      total: n[k],
      value: p[k],
      rest: D.max(0, goal.minus(current)).toFixed(),
      percent: D.min(100, current.div(goal).mul(100)).toDP(2, D.ROUND_DOWN).toNumber()
    }
  })
}
export function vipLabel(x) {
  return (
    'VIP ' +
    x.level +
    ' · ' +
    (x.amount == null ? '待结算' : x.amount === '0' ? '查看等级' : '返 ' + x.amount + ' ' + x.asset)
  )
}
export function validVipEntry(r) {
  if (
    !r ||
    !seq(r.seq) ||
    !id(r.id) ||
    !id(r.order) ||
    !seq(r.fill) ||
    !seq(r.revision) ||
    !positive(r.volume) ||
    !Number.isInteger(r.level) ||
    vipLevel(r) !== r.level ||
    vipLevels[r.level]?.percent !== r.percent ||
    !time(r.atMs) ||
    !time(r.matchedMs) ||
    r.atMs < r.matchedMs ||
    !assets.slice(1).includes(r.symbol) ||
    !(r.venue === 'perp'
      ? r.wallet === 'futures'
      : r.venue === 'spot' && ['spot', 'margin:' + r.symbol].includes(r.wallet)) ||
    !['buy', 'sell'].includes(r.side) ||
    typeof r.maker !== 'boolean' ||
    !digits(r.xlanOffset) ||
    ![null, 'standard', 'applied', 'pending'].includes(r.bnb) ||
    (r.bnb !== null && r.xlanOffset !== '0') ||
    !(r.xlanReceipt === null || id(r.xlanReceipt)) ||
    (r.xlanOffset !== '0' && !r.xlanReceipt)
  )
    return false
  if (r.bnb === 'pending')
    return (
      r.state === 'pending' &&
      r.wallet.startsWith('margin:') &&
      ['basis', 'asset', 'amount', 'movement', 'settledMs'].every((k) => r[k] === null)
    )
  const asset = r.bnb === 'applied' ? 'BNB' : r.venue === 'spot' && r.side === 'buy' ? r.symbol : 'USDT'
  if (
    r.asset !== asset ||
    !positive(r.basis) ||
    !digits(r.amount) ||
    !time(r.settledMs) ||
    r.settledMs < r.atMs
  )
    return false
  const expected = new D(r.basis).mul(r.percent).div(100).toDP(8, D.ROUND_DOWN)
  return (
    expected.eq(r.amount) &&
    (expected.gt(0)
      ? seq(r.movement) && r.state === 'credited'
      : r.movement === null && r.state === (r.level ? 'dust' : 'counted'))
  )
}
export function validVipPage(v, owner, { market = 'all', credits = false, reference = '' } = {}) {
  const m = v?.summary,
    p = m?.progress,
    r = v?.policy
  if (
    !owner ||
    v?.owner !== owner ||
    v.subject !== owner ||
    v.scope !== 'mine' ||
    !time(v.serverMs) ||
    v.windowMs !== windowMs ||
    !r ||
    r.version !== 1 ||
    typeof r.active !== 'boolean' ||
    !(r.revision === '0' ? !r.active && r.atMs === null : seq(r.revision) && time(r.atMs)) ||
    !Array.isArray(v.levels) ||
    v.levels.length !== vipLevels.length ||
    !v.levels.every((l, i) => l && Object.keys(vipLevels[i]).every((k) => l[k] === vipLevels[i][k])) ||
    !p ||
    !time(p.asOfMs) ||
    p.asOfMs < v.serverMs ||
    p.level !== vipLevel(p) ||
    p.level < 0 ||
    !(m.count === '0' || seq(m.count)) ||
    !(
      p.expires === null ||
      (p.expires &&
        time(p.expires.atMs) &&
        p.expires.atMs > p.asOfMs &&
        p.expires.atMs <= p.asOfMs + windowMs &&
        positive(p.expires.volume) &&
        ['spot', 'perp'].includes(p.expires.venue))
    ) ||
    !Array.isArray(m.totals) ||
    !m.totals.every((x) => x && assets.includes(x.asset) && positive(x.amount)) ||
    new Set(m.totals.map((x) => x.asset)).size !== m.totals.length ||
    !Array.isArray(v.items) ||
    v.items.length > 20 ||
    new Set(v.items.map((x) => x?.id)).size !== v.items.length ||
    !(v.next === null || (v.items.length === 20 && seq(v.next) && v.next === v.items.at(-1).seq))
  )
    return false
  return v.items.every(
    (x, i) =>
      validVipEntry(x) &&
      new D(x.revision).lte(r.revision) &&
      (!i || new D(x.seq).lt(v.items[i - 1].seq)) &&
      (!reference || [x.id, x.order].includes(reference)) &&
      (!credits || x.state === 'credited') &&
      (market === 'all' || market === vipMarket(x))
  )
}
export function validVipEffect(f) {
  const x = f?.vip
  if (!x || !id(x.id) || !Number.isInteger(x.level) || !vipLevels[x.level]) return false
  if (f.bnbDiscount?.state === 'pending') return x.amount === null && x.asset === null
  const offset = f.xlan?.refund ?? '0'
  if (
    !positive(f.paid) ||
    !digits(offset) ||
    !digits(x.amount) ||
    f.asset !== x.asset ||
    !assets.includes(x.asset)
  )
    return false
  const net = new D(f.paid).minus(offset)
  return net.gt(0) && net.mul(vipLevels[x.level].percent).div(100).toDP(8, D.ROUND_DOWN).eq(x.amount)
}
// The estimate never reduces the fee reserve or increases order capacity.
export function vipEstimate(reply, owner, review, profile = {}) {
  const p = reply?.progress,
    rule = reply?.policy
  if (
    !owner ||
    reply?.owner !== owner ||
    !p ||
    !rule ||
    rule.version !== 1 ||
    rule.active !== true ||
    !seq(rule.revision) ||
    !time(rule.atMs) ||
    !time(reply.serverMs) ||
    !time(p.asOfMs) ||
    p.asOfMs !== reply.serverMs ||
    !Number.isInteger(p.level) ||
    p.level < 1 ||
    p.level !== vipLevel(p) ||
    vipLevels[p.level]?.percent !== p.percent ||
    !review
  )
    return null
  const exit = review.trade && review.request
  const body = review.body || {}
  const venue = exit ? 'spot' : body.venue
  const bnb = exit
    ? review.bnb?.enabled
    : venue === 'perp'
      ? profile.bnbFeePreference?.futures?.enabled
      : profile.bnbFeePreference?.enabled
  const xlan = exit ? xlanMarketMode(review.xlan,'margin','spot') : xlanMarketMode(profile.xlanPreference,body.wallet,venue)
  const fees = exit
    ? { asset: review.trade.side === 'buy' ? review.request.symbol : 'USDT', taker: review.trade.fee }
    : review.fees
  if (!fees || !assets.includes(fees.asset) || ![fees.maker, fees.taker].some(positive)) return null
  const hint = { level: p.level, percent: p.percent, amounts: '' }
  if (bnb !== false || !['off', 'earn'].includes(xlan) || body.intent === 'close' || review.condition)
    return hint
  const calc = (x) => new D(x).mul(p.percent).div(100).toDP(8, D.ROUND_DOWN).toFixed()
  const values = []
  if (!exit && body.type !== 'market' && positive(fees.maker)) values.push('挂单 ' + calc(fees.maker))
  if (body.type !== 'limit_maker' && body.timeInForce !== 'GTX' && positive(fees.taker))
    values.push('吃单 ' + calc(fees.taker))
  if (!values.length) return null
  hint.amounts = values.join(' / ') + ' ' + fees.asset
  return hint
}
export function vipTransferSource(page, owner, reference, asset) {
  if (!id(reference) || !validVipPage(page, owner, { reference }) || page.items.length !== 1) return null
  const row = page.items[0]
  if (row.id !== reference || row.asset !== asset || row.state !== 'credited') return null
  return { id: row.id, asset: row.asset, amount: row.amount, movement: row.movement }
}
