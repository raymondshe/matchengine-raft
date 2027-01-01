export const basisAssets = ['BTC', 'ETH', 'BNB', 'SOL']
export const basisViews = {
  history: '成本变动',
  lots: '剩余批次',
  sales: '卖出记录',
  sources: '成本来源',
  received: '划入批次',
  path: '划转路径'
}
export const basisRules = [
  '统计现货钱包内的持仓与卖出盈亏。转入沿用原始成本，按进入当前钱包的流水顺序先入先出。可用和冻结都在持仓内。冻结、解冻不改变持仓成本。',
  '现货买入按扣费后的实收数量计入成本。卖出按扣费后的收入计盈亏。另付的 BNB 按抵扣凭证价格折算。资金账户的返费另计。若手续费扣完买入数量，本笔支付直接计为亏损。',
  '同币划转、活期申赎、逐仓结算和提币退回保留原批次。活期复投只消耗本次奖励。划转本身不产生盈亏。资金账户用 USDT 闪兑购入后转到现货，也可追溯成本。',
  '计入现货直接与 USDT 的闪兑。外部充值、奖励、借币和非 USDT 币币兑换等来源没有现货买入成本，单列为未知。其他账户的交易盈亏不并入现货。',
  '卖出时如有成本未知的部分，按数量分摊净收入，只计算成本已知部分的盈亏。剩余批次保留分摊尾差。浮盈亏采用 90 秒内的参考价，不预扣未来卖出费用。'
]
export const basisWallet = (w) =>
  ({ spot: '现货', funding: '资金', earn: '活期', withdrawal: '提币冻结', futures: '合约' })[w] ||
  w.slice(7) + ' 逐仓'
export const basisKind = (r) =>
  r.reason === '账户划入'
    ? '账户划转'
    : r.reason === '逐仓结算转入'
      ? '逐仓结算'
      : r.reason === '逐仓自动补仓划入'
        ? '逐仓自动补仓'
        : r.reason === '多账户还款划入'
          ? '多账户还款'
          : r.reason
export const basisKey = (r) => r.rank || r.seq
export const walletForBasis = (w, a) =>
  basisAssets.includes(a) &&
  (['spot', 'funding', 'withdrawal', 'earn'].includes(w) ||
    w === 'margin:' + a ||
    (w === 'futures' && a === 'BNB'))
const carryToSpot = ['账户划入', '活期赎回', '活期到期转回', '逐仓结算转入']
function linked(from, to, reason, asset) {
  if (!walletForBasis(from, asset) || !walletForBasis(to, asset) || from === to) return false
  const margin = 'margin:' + asset
  switch (reason) {
    case '账户划入':
      return ![from, to].some((w) => ['withdrawal', 'earn'].includes(w))
    case '活期申购':
      return ['spot', 'funding'].includes(from) && to === 'earn'
    case '活期奖励复投':
      return from === 'spot' && to === 'earn'
    case '活期赎回':
      return from === 'earn' && ['funding', 'spot'].includes(to)
    case '活期到期转回':
      return from === 'earn' && to === 'spot'
    case '逐仓结算转入':
      return from === margin && to === 'spot'
    case '逐仓自动补仓划入':
      return from === 'spot' && to === margin
    case '多账户还款划入':
      return ['spot', 'funding'].includes(from) && to === margin
    case '提币待核销':
      return from === 'funding' && to === 'withdrawal'
    case '提币退回资金账户':
      return from === 'withdrawal' && to === 'funding'
    default:
      return false
  }
}

export const basisLabel = (r) =>
  ({
    expense: '手续费扣完买入量',
    buy: '现货买入',
    sell: '现货卖出',
    convertIn: '闪兑买入',
    convertOut: '闪兑卖出'
  })[r.kind] || r.reason
export const basisWhen = (t) => new Date(t * 1000 + 28800000).toISOString().slice(5, 19).replace('T', ' ')
export const basisSigned = (v) => (v == null ? '—' : v === '0' || v.startsWith('-') ? v : '+' + v)
export const basisUp = (r) => ['in', 'buy', 'convertIn', 'expense'].includes(r.kind)
export function basisQuery(q) {
  const query = { asset: q.asset, view: q.view }
  if (q.scope === 'platform') {
    query.scope = q.scope
    query.uid = q.owner
  }
  if (q.event) query.event = q.event
  if (q.cursor) query.cursor = q.cursor
  return (
    '/wallets/spot-basis?' +
    Object.entries(query)
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
  )
}
const positive = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
const time = (v) => Number.isSafeInteger(v) && v > 0 && v < 8000000000000
const count = (v) => Number.isSafeInteger(v) && v >= 0
const uid = (v) => typeof v === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(v)
const less = (a, b) => a.length < b.length || (a.length === b.length && a < b)
const money = (v) => typeof v === 'string' && /^-?(0|[1-9]\d{0,30})(\.\d{0,7}[1-9])?$/.test(v) && v !== '-0'
const qty = (v) => money(v) && !v.startsWith('-')
const price = (v) => qty(v) && v !== '0'
const check = (b) => {
  if (!b) throw Error('无法核对现货成本')
}
const id = (v) => typeof v === 'string' && v.length > 0 && v.length <= 80
const opLabels = { buy: '买入成交交割', sell: '卖出成交交割', convertIn: '闪兑到账', convertOut: '闪兑支付' }
export function basisModel(D) {
  const atom = (v) => {
    check(money(v))
    const [a, b = ''] = v.split('.')
    const n = a + b.padEnd(8, '0')
    return D ? new D(n) : BigInt(n)
  }
  const add = (a, b) => (D ? a.plus(b) : a + b)
  const sub = (a, b) => (D ? a.minus(b) : a - b)
  const equal = (a, b) => (D ? a.eq(b) : a === b)
  const le = (a, b) => (D ? a.lte(b) : a <= b)
  const ratio = (n, q, d) => (D ? n.times(q).divToInt(d) : (n * q) / d)
  const sum = (a, b, c) => check(equal(add(atom(a), atom(b)), atom(c)))
  const diff = (a, b, c) => check(equal(sub(atom(a), atom(b)), atom(c)))
  function summary(s, at) {
    for (const k of [
      'free',
      'held',
      'total',
      'known',
      'unknown',
      'cost',
      'sold',
      'priced',
      'unpriced',
      'saleCost',
      'expense'
    ])
      check(qty(s[k]))
    check(count(s.lots) && count(s.sales) && money(s.unpricedProceeds) && money(s.proceeds))
    sum(s.known, s.unknown, s.total)
    sum(s.free, s.held, s.total)
    sum(s.priced, s.unpriced, s.sold)
    check((s.lots === 0) === (s.total === '0') && (s.sales === 0) === (s.sold === '0'))
    if (s.priced === '0') check(s.proceeds === '0' && s.saleCost === '0')
    if (s.priced === '0' && s.expense === '0') check(s.realized === null)
    else check(equal(sub(sub(atom(s.proceeds), atom(s.saleCost)), atom(s.expense)), atom(s.realized)))
    if (s.unpriced === '0') check(s.unpricedProceeds === '0')
    if (s.known === '0') check(s.average === null && s.cost === '0')
    else check(qty(s.average) && equal(atom(s.average), ratio(atom(s.cost), atom('1'), atom(s.known))))
    if (s.price !== null)
      check(price(s.price) && time(s.priceAt) && s.priceAt <= at && at - s.priceAt <= 90000)
    else check(s.priceAt === null)
    if (s.price === null || s.known === '0') check(s.value === null && s.floating === null)
    else {
      check(equal(atom(s.value), ratio(atom(s.price), atom(s.known), atom('1'))))
      diff(s.value, s.cost, s.floating)
    }
  }
  function line(r, through, part, asset, v2) {
    check(
      positive(r.seq) &&
        !less(through, r.seq) &&
        time(r.created) &&
        id(r.reason) &&
        (price(r.quantity) || (!part && r.kind === 'expense' && r.quantity === '0'))
    )
    if (part) {
      if (v2) {
        check(qty(r.usedBefore) && le(add(atom(r.usedBefore), atom(r.quantity)), atom(r.initial)))
        check(positive(r.rank) && r.carry === undefined)
        if (r.origin !== null) {
          const o = r.origin
          check(
            positive(o.seq) &&
              less(o.seq, r.seq) &&
              walletForBasis(o.wallet, asset) &&
              time(o.created) &&
              id(o.reason) &&
              count(o.hops) &&
              o.hops > 0
          )
          check(
            price(o.quantity) &&
              qty(o.offset) &&
              le(add(atom(o.offset), atom(r.initial)), atom(o.quantity)) &&
              carryToSpot.includes(r.reason)
          )
          if (o.cost === null) check(r.initialCost === null)
          else check(qty(o.cost) && qty(r.initialCost) && le(atom(r.initialCost), atom(o.cost)))
        } else check(!carryToSpot.includes(r.reason))
        if (r.initialCost !== null) {
          const initial = atom(r.initial),
            used = atom(r.usedBefore),
            offset = atom(r.origin?.offset || '0')
          const base = atom(r.origin?.cost ?? r.initialCost),
            units = atom(r.origin?.quantity ?? r.initial)
          const due = (portion) => ratio(base, add(offset, portion), units)
          check(equal(atom(r.initialCost), sub(due(initial), due(atom('0')))))
          check(equal(atom(r.cost), sub(due(add(used, atom(r.quantity))), due(used))))
        }
      }
      check(price(r.initial) && le(atom(r.quantity), atom(r.initial)))
      if (r.initialCost === null) check(r.cost === null)
      else check(qty(r.cost) && qty(r.initialCost) && le(atom(r.cost), atom(r.initialCost)))
      return
    }
    if (r.kind === 'expense') {
      check(
        r.reason === '买入成交交割' &&
          r.quantity === '0' &&
          r.known === '0' &&
          r.cost === null &&
          price(r.fee) &&
          r.bnb === '0' &&
          r.bnbValue === '0'
      )
      check(
        r.sources === 0 &&
          r.proceeds === null &&
          price(r.cash) &&
          r.net === r.cash &&
          r.realized === '-' + r.cash &&
          uid(r.order) &&
          positive(r.fill) &&
          r.swap === null
      )
      return
    }
    const entry = basisUp(r),
      trade = ['buy', 'sell'].includes(r.kind),
      convert = ['convertIn', 'convertOut'].includes(r.kind)
    check(trade || convert ? opLabels[r.kind] === r.reason : ['in', 'out'].includes(r.kind))
    check((r.order === null && r.fill === null) || (trade && uid(r.order) && positive(r.fill)))
    check(r.swap === null ? !convert : uid(r.swap) && !trade)
    check(
      count(r.sources) && entry === (r.sources === 0) && qty(r.known) && le(atom(r.known), atom(r.quantity))
    )
    check([r.bnb, r.fee, r.bnbValue].every(qty) && (r.bnb === '0' ? r.bnbValue === '0' : r.fee === '0'))
    if (!trade) check(r.fee === '0' && r.bnb === '0')
    if (trade || convert) {
      check(price(r.cash))
      if (entry) sum(r.cash, r.bnbValue, r.net)
      else check(equal(atom(r.net), sub(sub(atom(r.cash), atom(r.bnbValue)), atom(r.fee))))
    } else check(r.cash === null && r.net === null)
    if (r.carry !== undefined) {
      const c = r.carry
      check(
        v2 &&
          r.kind === 'in' &&
          !r.swap &&
          positive(c.debit) &&
          less(c.debit, r.seq) &&
          linked(c.from, 'spot', r.reason, asset) &&
          uid(c.reference) &&
          count(c.lots) &&
          c.lots > 0
      )
    } else if (v2) check(!carryToSpot.includes(r.reason))
    if (entry && !r.carry) check(r.cost === r.net && r.known === (r.net === null ? '0' : r.quantity))
    if (r.known === '0') check(r.cost === null)
    else check(qty(r.cost))
    if (!entry && r.net !== null && r.known !== '0') {
      check(equal(atom(r.proceeds), ratio(atom(r.net), atom(r.known), atom(r.quantity))))
      diff(r.proceeds, r.cost, r.realized)
    } else check(r.realized === null && r.proceeds === null)
  }
  function valid(r, q) {
    try {
      check(
        id(q.owner) &&
          id(q.actor) &&
          q.owner === r.owner &&
          q.actor === r.actor &&
          q.scope === r.scope &&
          (q.scope === 'mine' ? q.actor === q.owner : q.scope === 'platform') &&
          basisAssets.includes(r.asset) &&
          r.asset === q.asset &&
          Object.prototype.hasOwnProperty.call(basisViews, r.view) &&
          r.view === q.view &&
          r.event === (q.event || null)
      )
      check(
        time(r.asOfMs) &&
          count(r.count) &&
          (r.through === '0' || positive(r.through)) &&
          Array.isArray(r.items) &&
          r.items.length <= 20 &&
          r.items.length <= r.count
      )
      summary(r.summary, r.asOfMs)
      if (r.view === 'lots') check(r.summary.lots === r.count)
      if (r.view === 'sales') check(r.summary.sales === r.count)
      const v2 = r.method === 'fifo-carry-v2'
      check(v2 || r.method === undefined)
      const parts = ['lots', 'sources', 'received'].includes(r.view)
      const target = r.target
      let prev = q.cursor?.split('.')[0]
      if (r.view === 'path') {
        check(v2 && positive(q.event))
        line(target, r.through, true, r.asset, true)
        check(
          target.rank === q.event &&
            target.origin?.hops === r.count &&
            r.count > 0 &&
            target.quantity === target.initial &&
            target.cost === target.initialCost
        )
        if (q.match)
          check(
            q.match.rank === q.event &&
              target.seq === q.match.seq &&
              target.initial === q.match.initial &&
              target.initialCost === q.match.initialCost &&
              target.origin.seq === q.match.origin.seq
          )
        let newer = null
        for (const h of r.items) {
          check(
            positive(h.seq) &&
              positive(h.debit) &&
              less(h.debit, h.seq) &&
              !less(target.seq, h.seq) &&
              less(target.origin.seq, h.debit)
          )
          check(
            uid(h.reference) &&
              linked(h.from, h.to, h.reason, r.asset) &&
              time(h.created) &&
              price(h.quantity) &&
              le(atom(target.initial), atom(h.quantity))
          )
          if (!prev)
            check(
              h.to === 'spot' &&
                h.seq === target.seq &&
                h.created === target.created &&
                h.reason === target.reason
            )
          else check(less(h.seq, prev))
          if (newer) check(less(h.seq, newer.debit) && newer.from === h.to)
          newer = h
          prev = h.seq
        }
        if (!r.next) check(newer?.from === target.origin.wallet)
      } else if (r.view === 'sources' || r.view === 'received') {
        line(target, r.through, false, r.asset, v2)
        check(target.seq === q.event && r.count > 0)
        if (r.view === 'sources') check(target.sources === r.count)
        else check(v2 && target.carry?.lots === r.count)
      } else check(!q.event && target === null)
      let total = atom('0'),
        known = total,
        cost = total,
        last
      if (r.view !== 'path')
        for (const row of r.items) {
          line(row, r.through, parts, r.asset, v2)
          const current = parts && v2 ? row.rank : row.seq
          check(!prev || less(current, prev))
          if (parts && last)
            check(row.seq === last.seq ? !!row.origin && !!last.origin : less(row.seq, last.seq))
          if (r.view === 'sources') check(less(row.seq, target.seq))
          if (v2 && r.view === 'lots') sum(row.usedBefore, row.quantity, row.initial)
          if (r.view === 'received')
            check(
              row.usedBefore === '0' &&
                row.seq === target.seq &&
                row.reason === target.reason &&
                row.created === target.created &&
                row.origin &&
                row.initial === row.quantity &&
                row.cost === row.initialCost
            )
          if (r.view === 'sales') check(['sell', 'convertOut'].includes(row.kind))
          if (parts) {
            total = add(total, atom(row.quantity))
            if (row.cost !== null) {
              known = add(known, atom(row.quantity))
              cost = add(cost, atom(row.cost))
            }
          }
          prev = current
          last = row
        }
      if (parts && !q.cursor && !r.next) {
        const basis = r.target || r.summary
        check(
          equal(total, atom(r.target ? r.target.quantity : r.summary.total)) &&
            equal(known, atom(basis.known)) &&
            equal(cost, atom(basis.cost || '0'))
        )
      }
      if (!q.cursor) check(r.items.length === Math.min(r.count, 20) && !!r.next === r.count > 20)
      return (
        r.next === null ||
        (r.items.length === 20 &&
          typeof r.next === 'string' &&
          r.next.startsWith(prev + '.') &&
          /^[1-9]\d{0,18}\.[0-9a-f]{64}$/.test(r.next))
      )
    } catch {
      return false
    }
  }
  return { valid }
}
