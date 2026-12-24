import Decimal from 'decimal.js'
import { venueSymbols } from './venueMarkets.js'
const D = Decimal.clone({ precision: 64 })
const symbols = venueSymbols.spot
const assets = ['USDT', ...symbols, 'XLAN']
const wallets = [
  'spot',
  'funding',
  'earn',
  'merchant_bond',
  'futures',
  'withdrawal',
  ...venueSymbols.margin.map((c) => 'margin:' + c)
]
export const reserveLabels = {
  order: '交易挂单',
  condition: '条件委托预留',
  proceeds: '组合委托所得',
  position: '合约保证金',
  convert: '限价闪兑',
  ad: '卖币广告库存',
  escrow: 'C2C 订单托管',
  withdrawal: '提币及手续费',
  launch:'XLAN 奖励池',
  bond: 'U 商保证金'
}
export const hints = {
  order: '挂单按未成交部分占用资金，撤单或成交后重新结算。合约开仓单还会预留手续费。',
  condition: '条件单预留尚未交给挂单的资金。关联挂单的占用另列，触发或撤销时重新核对。',
  proceeds: '组合委托已成交的所得暂时保留，用于后续止盈止损。首单结束后按实际成交量结转。',
  position: '当前持仓保证金。浮动盈亏已计入合约净资产，未计入可用余额。',
  convert: '按限价闪兑的支付数量冻结，成交、过期或取消后结算。',
  ad: '卖币广告尚未售出的库存。有人下单后，对应金额转为订单托管。',
  escrow: '该笔订单由平台托管。请从订单页核实到账情况和处理进度。',
  withdrawal: '含提币数量和手续费。审核、签名和链上确认期间继续冻结。',
  launch:'已投入奖励池，期间暂停抵扣。可提前赎回，到期自动解锁。',
  bond: '已缴纳的 U 商保证金。担保和待处理赔付使用同一笔资金。'
}
const nat = (v) => Number.isSafeInteger(v) && v >= 0
const time = (v) => nat(v) && v > 0 && v < 253400000000000
const money = (v) => typeof v === 'string' && /^(0|[1-9]\d{0,28})(\.\d{0,7}[1-9])?$/.test(v)
const signed = (v) =>
  money(v) || (typeof v === 'string' && v.startsWith('-') && v !== '-0' && money(v.slice(1)))
const exact = (n, p) =>
  n.eq(0) ? '0' : p === null ? null : n.times(p).toDecimalPlaces(8, D.ROUND_DOWN).toFixed()
const quoteKey = (venue, symbol) => venue + '/' + symbol
const net = (a, b, p) => ([a, b, p].includes(null) ? null : new D(a).minus(b).plus(p).toFixed())
const zero = '0'
export const add = (a, b) => (a === null || b === null ? null : new D(a).plus(b).toFixed())
export const sum = (rows, key) => rows.reduce((t, x) => add(t, x[key]), zero)
export function validPortfolio(r, owner, details = true) {
  try {
    if (
      !owner ||
      r?.owner !== owner ||
      r.actor !== owner ||
      r.scope !== 'mine' ||
      r.details !== details ||
      !time(r.asOfMs) ||
      !time(r.serverMs) ||
      r.serverMs < r.asOfMs ||
      typeof r.through !== 'string' ||
      !/^\d{1,19}$/.test(r.through) ||
      !Array.isArray(r.items) ||
      !Array.isArray(r.quotes) ||
      !Array.isArray(r.positions) ||
      r.items.length > 64 ||
      r.quotes.length > 8 ||
      r.positions.length > 4
    )
      return false
    const quotes = new Map(),
      used = new Set(),
      seen = new Set()
    let expiry = null
    for (const q of r.quotes) {
      const key = quoteKey(q.venue, q.symbol)
      if (
        !['spot', 'perp'].includes(q.venue) ||
        !symbols.includes(q.symbol) ||
        quotes.has(key) ||
        (q.price === null ? q.observedMs !== null : !money(q.price) || q.price === '0' || !nat(q.observedMs))
      )
        return false
      const fresh = q.price !== null && q.observedMs <= r.serverMs && r.serverMs - q.observedMs <= 90000
      if (q.fresh !== fresh) return false
      if (fresh) expiry = Math.min(expiry ?? Infinity, q.observedMs + 90000)
      quotes.set(key, fresh ? q.price : null)
    }
    if (r.validUntilMs !== expiry) return false
    function get(venue, symbol) {
      const k = quoteKey(venue, symbol)
      if (!quotes.has(k)) throw Error('缺失估值依据')
      used.add(k)
      return quotes.get(k)
    }
    let profit = zero
    for (const row of r.positions) {
      if (!nat(row.open) || row.open < 1 || seen.has(row.symbol)) return false
      const px = get('perp', row.symbol)
      if (px === null ? row.unrealized !== null : !signed(row.unrealized)) return false
      seen.add(row.symbol)
      profit = add(profit, row.unrealized)
    }
    const accounts = new Set()
    let ok = true
    for (const x of r.items) {
      const key = x.wallet + '/' + x.asset
      if (
        !wallets.includes(x.wallet) ||
        !assets.includes(x.asset) ||
        accounts.has(key) ||
        ![x.free, x.held, x.principal, x.interest].every(money) ||
        x.excluded !== (x.asset === 'XLAN')
      )
        return false
      accounts.add(key)
      if (!x.wallet.startsWith('margin:') && (x.principal !== '0' || x.interest !== '0')) return false
      if (x.wallet.startsWith('margin:') && !['USDT', x.wallet.slice(7)].includes(x.asset)) return false
      if (details) {
        if (!money(x.explained) || !nat(x.locks) || (x.explained === '0') !== (x.locks === 0)) return false
        ok = ok && x.explained === x.held
      } else if (x.locks !== null || x.explained !== null) return false
      const px = x.excluded ? null : x.asset === 'USDT' ? '1' : get('spot', x.asset)
      const gross = exact(new D(x.free).plus(x.held), px),
        debt = exact(new D(x.principal).plus(x.interest), px)
      const p = key === 'futures/USDT' ? profit : zero
      if (gross !== x.gross || x.debt !== debt || x.unrealized !== p || x.net !== net(gross, debt, p))
        return false
    }
    if (
      used.size !== quotes.size ||
      r.reconciled !== (details ? ok : null) ||
      (seen.size && !accounts.has('futures/USDT'))
    )
      return false
    const included = r.items.filter((i) => !i.excluded)
    const gross = sum(included, 'gross'),
      debt = sum(included, 'debt')
    return (
      r.total.gross === gross &&
      r.total.debt === debt &&
      r.total.unrealized === profit &&
      r.total.net === net(gross, debt, profit)
    )
  } catch {
    return false
  }
}
export function validReserves(r, owner, pocket, offset = 0, size = 20) {
  try {
    if (
      !owner ||
      r?.owner !== owner ||
      r.actor !== owner ||
      r.scope !== 'mine' ||
      !time(r.serverMs) ||
      r.wallet !== pocket.wallet ||
      r.asset !== pocket.asset ||
      !nat(r.count) ||
      r.offset !== offset ||
      !money(r.held) ||
      !money(r.explained) ||
      !Array.isArray(r.items) ||
      r.items.length !== Math.min(size, r.count - offset)
    )
      return false
    const more = r.count > offset + size
    if (
      more
        ? typeof r.next !== 'string' ||
          !/^\d{1,12}\.[0-9a-f]{64}$/.test(r.next) ||
          Number(r.next.split('.')[0]) !== offset + size
        : r.next !== null
    )
      return false
    const ids = new Set()
    for (const x of r.items) {
      if (
        x.wallet !== r.wallet ||
        x.asset !== r.asset ||
        !Object.hasOwn(reserveLabels, x.source) ||
        x.state !== 'reserved' ||
        !money(x.amount) ||
        x.amount === '0' ||
        !nat(x.created) ||
        typeof x.reference !== 'string' ||
        !/^[A-Za-z0-9_:-]{1,96}$/.test(x.reference) ||
        x.id !== x.source + ':' + x.reference ||
        ids.has(x.id) ||
        !['', 'buy', 'sell', 'long', 'short'].includes(x.side) ||
        !['', 'USDT', ...symbols].includes(x.symbol)
      )
        return false
      ids.add(x.id)
    }
    const shown = new D(sum(r.items, 'amount'))
    return r.count === r.items.length ? shown.eq(r.explained) : shown.lt(r.explained)
  } catch {
    return false
  }
}
export function groups(r, by) {
  if (!r) return []
  const map = new Map()
  for (const row of r.items) {
    const key = row[by]
    if (!map.has(key)) map.set(key, [])
    map.get(key).push(row)
  }
  return [...map]
    .map(([key, items]) => {
      const priced = items.filter((x) => !x.excluded),
        excluded = priced.length === 0
      const gross = excluded ? null : sum(priced, 'gross'),
        net = excluded ? null : sum(priced, 'net')
      const held = items.some((x) => x.held !== '0' || x.explained !== '0'),
        debt = items.some((x) => x.principal !== '0' || x.interest !== '0')
      const ratio =
        r.total.gross !== null && r.total.gross !== '0' && gross !== null
          ? new D(gross).div(r.total.gross).times(100).toNumber()
          : null
      return {
        key,
        items,
        gross,
        net,
        ratio,
        held,
        debt,
        excluded,
        small:
          !held &&
          !debt &&
          items.every((x) => !x.excluded) &&
          net !== null &&
          gross !== null &&
          new D(gross).lt(1) &&
          new D(net).gte(0) &&
          new D(net).lt(1)
      }
    })
    .sort((a, b) => new D(b.gross ?? -1).cmp(a.gross ?? -1) || a.key.localeCompare(b.key))
}
export function formatValue(s, precision = 2) {
  if (s === null || s === undefined) return '—'
  const x = new D(s),
    v = x.toFixed(precision, D.ROUND_HALF_UP)
  if (!x.eq(0) && new D(v).eq(0)) return (x.lt(0) ? '−' : '') + '<' + new D(10).pow(-precision).toFixed()
  const [whole, fraction] = v.split('.')
  return whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (fraction ? '.' + fraction : '')
}
export const shareLabel = (v) => (v === null ? '—' : v > 0 && v < 0.01 ? '<0.01%' : v.toFixed(2) + '%')
export const hasGap = (x) => x.held !== x.explained
export const heldPrefix = (x) => reserveLabels[x.source] + (x.symbol ? ' · ' + x.symbol : '')
