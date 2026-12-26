import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { ledgerAudit } from './ledger.js'
const states = { active: '挂单中', filled: '全部成交', partial: '部分成交后结束', closed: '未成交结束' }
const status = {
  open: '挂单中',
  filled: '已成交',
  cancelled: '已撤销',
  expired_in_match: '自成交保护',
  expired: '已结束'
}
const methods = { flat: '均分', ascending: '递增', descending: '递减', random: '随机' }
const venues = { spot: '现货', margin: '逐仓杠杆', futures: '永续合约' }
const coins = ['ETH', 'SOL', 'BTC', 'BNB']
const time = (t) => beijingTime(t).replace(' 北京时间', '')
const safe = (p) =>
  p?.owner &&
  p.id &&
  Object.hasOwn(states, p.state) &&
  Object.hasOwn(venues, p.spec?.market) &&
  coins.includes(p.spec.symbol) &&
  Object.hasOwn(methods, p.spec.distribution) &&
  Number.isSafeInteger(p.spec.parts) &&
  p.spec.parts >= 2 &&
  p.spec.parts <= 20
const short = (s) => s.slice(0, 8) + '…' + s.slice(-6)
const pair = (a, b) => el('div', {}, a, el('small', { class: 'muted' }, b))
const side = (s) =>
  s.market === 'futures'
    ? (s.contract ? '平' : '开') +
      ((s.side === 'buy') !== !!s.contract ? '多' : '空') +
      (s.contract ? '' : ' ' + s.leverage + '×')
    : s.side === 'buy'
      ? '买入'
      : '卖出'
const fees = (f) =>
  (f.paidByAsset || [{ asset: f.asset, amount: f.paid }]).map((a) => a.amount + ' ' + a.asset).join(' + ')
const endpoint = '/orders/scaled'
function detail(batch, user, current) {
  const dlg = el('dialog', {
    class: 'insurance-dialog twap-info grid-info scaled-info',
    'aria-label': '分批委托明细'
  })
  let version = 0
  const facts = el('dl', { class: 'tron-receipt-facts' }),
    body = el('div', { class: 'twap-events grid-events scaled-events' })
  dlg.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '分批委托明细'),
      el(
        'div',
        { class: 'row' },
        button('刷新', load, 'btn small'),
        button('关闭', () => dlg.close(), 'btn small')
      )
    ),
    facts,
    body
  )
  dlg.onclose = () => {
    version++
    dlg.remove()
  }
  document.body.append(dlg)
  dlg.showModal()
  const fact = (a, b) => [el('dt', {}, a), el('dd', {}, b)]
  async function load() {
    const v = ++version,
      ok = () => v === version && dlg.open && current()
    body.replaceChildren(note('读取中…'))
    facts.replaceChildren()
    try {
      const query = new URLSearchParams({ scope: 'platform', uid: batch.owner, id: batch.id })
      const r = await api(endpoint + '/detail?' + query)
      if (!ok()) return
      const p = r.batch
      if (
        r.scope !== 'platform' ||
        r.owner !== user ||
        !safe(p) ||
        p.id !== batch.id ||
        p.owner !== batch.owner ||
        r.items.length !== p.spec.parts ||
        !r.items.every(
          (x, i) =>
            x.level === i + 1 &&
            x.price === p.snapshot.layout.rows[i].price &&
            x.quantity === p.snapshot.layout.rows[i].quantity
        )
      )
        throw Error('委托明细与原记录不符')
      const s = p.spec,
        asset = p.snapshot.layout.asset
      facts.replaceChildren(
        ...[
          fact('顾客 UID', p.owner),
          fact('分批编号', p.id),
          fact('交易', venues[s.market] + ' · ' + s.symbol + '/USDT · ' + side(s)),
          fact('创建时间', time(p.createdMs)),
          fact(
            '数量分配',
            methods[s.distribution] + (s.variance ? ' ±' + s.variance + '%' : '') + ' · ' + s.parts + ' 档'
          ),
          fact('下单方式', s.postOnly ? '只挂单' : '普通限价'),
          fact('原委托限价均价', p.limitAverage + ' USDT'),
          fact('实际成交均价', p.execution.average ? p.execution.average + ' USDT' : '—'),
          fact('成交 / 总量', p.filled + ' / ' + s.quantity + ' ' + s.symbol),
          fact('实际成交金额', p.execution.cash + ' USDT'),
          fact('在挂 / 余量', p.open + ' 笔 / ' + p.resting + ' ' + s.symbol),
          fact('挂单冻结', s.contract ? '只减仓' : p.execution.held + ' ' + asset),
          s.market === 'margin'
            ? fact('累计借入 / 上限', p.execution.borrowed + ' / ' + p.snapshot.borrow + ' ' + asset)
            : [],
          p.cancel ? fact('批量撤销', p.cancel.count + ' 笔 · ' + p.cancel.quantity + ' ' + s.symbol) : []
        ].flat()
      )
      body.replaceChildren(
        table(r.items, [
          ['level', '档'],
          ['id', '子单编号', short],
          ['price', '限价'],
          ['quantity', '委托量'],
          ['filled', '已成交'],
          ['average', '均价'],
          ['commission', '实付手续费', fees],
          ['state', '状态', (s) => status[s] || s],
          ...(s.market === 'margin' ? [['borrowed', '累计借入']] : [])
        ])
      )
    } catch (e) {
      if (ok()) body.replaceChildren(note(e.message))
    }
  }
  load()
  return dlg
}
export function scaledDesk(host, user, initial = '') {
  const login = session()
  let alive = true,
    version = 0,
    dlg
  const input = (name, value = '') =>
    el('input', { 'aria-label': name, placeholder: name, maxlength: 64, value })
  const select = (name, options) =>
    el(
      'select',
      { 'aria-label': name },
      Object.entries(options).map(([value, name]) => el('option', { value }, name))
    )
  const uid = input('分批顾客 UID', initial),
    id = input('分批编号'),
    market = select('市场', { '': '全部市场', ...venues }),
    symbol = select('交易对', {
      '': '全部交易对',
      ...Object.fromEntries(coins.map((s) => [s, s + '/USDT']))
    }),
    active = select('挂单状态', { '': '全部状态', true: '挂单中', false: '已结束' })
  const filters = { uid, id, market, symbol, active }
  const form = el(
    'form',
    { class: 'toolbar twap-query scaled-query' },
    Object.values(filters),
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        for (const f of Object.values(filters)) f.value = ''
        load([])
      },
      'btn small'
    )
  )
  const records = el('div', { class: 'twap-records scaled-records' }),
    pager = el('div', { class: 'row' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '分批委托'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      form,
      el('div', { class: 'panel-head' }, note('价格单位 USDT · 时间为北京时间'), pager),
      records
    )
  )
  function reset() {
    version++
    dlg?.close()
    pager.replaceChildren()
    records.replaceChildren()
  }
  form.oninput = reset
  form.onsubmit = (e) => {
    e.preventDefault()
    load([])
  }
  async function load(pages) {
    reset()
    const v = version,
      ok = () => alive && session() === login && v === version
    const query = new URLSearchParams({ scope: 'platform', limit: 20 })
    for (const [key, f] of Object.entries(filters)) if (f.value.trim()) query.set(key, f.value.trim())
    if (pages.length) query.set('before', pages.at(-1))
    records.append(note('正在读取…'))
    try {
      const r = await api(endpoint + '?' + query)
      if (!ok()) return
      if (
        r.owner !== user ||
        r.scope !== 'platform' ||
        !r.items.every(
          (p) =>
            safe(p) &&
            Object.entries({
              uid: p.owner,
              id: p.id,
              symbol: p.spec.symbol,
              market: p.spec.market,
              active: String(p.open > 0)
            }).every(([k, x]) => !query.has(k) || query.get(k) === x)
        )
      )
        throw Error('返回范围与所选条件不一致')
      if (pages.length) pager.append(button('上一页', () => load(pages.slice(0, -1)), 'btn small'))
      pager.append(
        button('刷新', () => load(pages), 'btn small'),
        note('第 ' + (pages.length + 1) + ' 页')
      )
      if (r.next) pager.append(button('下一页', () => load([...pages, r.next]), 'btn small'))
      records.replaceChildren(
        table(
          r.items,
          [
            ['createdMs', '创建时间', time],
            ['owner', '顾客 / 分批号', (v, p) => pair(short(v), short(p.id))],
            [
              'wallet',
              '市场 / 方向',
              (_, p) => pair(p.spec.symbol + '/USDT · ' + side(p.spec), venues[p.spec.market])
            ],
            [
              'limitAverage',
              '委托区间 / 分配',
              (_, p) =>
                pair(
                  p.spec.lower + ' – ' + p.spec.upper,
                  methods[p.spec.distribution] + ' · ' + p.spec.parts + ' 档'
                )
            ],
            ['filled', '已成 / 委托', (v, p) => v + ' / ' + p.spec.quantity],
            ['state', '状态', (v, p) => pair(states[v], '挂单 ' + p.open + ' 笔')]
          ],
          (p) =>
            button(
              '逐档明细',
              () => {
                dlg = detail(p, user, ok)
              },
              'btn small'
            )
        )
      )
    } catch (e) {
      if (ok())
        records.replaceChildren(
          note(e.message),
          button('重试', () => load(pages))
        )
    }
  }
  load([])
  return () => {
    alive = false
    reset()
  }
}
