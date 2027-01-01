import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { ledgerAudit } from './ledger.js'

const states = {
  active: '运行中',
  stopped: '已停止',
  protected: '保护停止',
  failed: '补单受阻',
  completed: '已完成',
  expired: '已到期'
}
const symbols = { BTC: 'BTC', ETH: 'ETH', SOL: 'SOL', BNB: 'BNB' }
const methods = { arithmetic: '等差', geometric: '等比' }
const orders = {
  filled: '已成交',
  open: '挂单中',
  cancelled: '已撤销',
  expired_in_match: '自成交保护',
  expired: '已结束'
}
const active = (p) => p.state === 'active'
const at = (v) => (v ? beijingTime(v).replace(' 北京时间', '') : '—')
const short = (s) => s.slice(0, 8) + '…' + s.slice(-6)
const pair = (a, b) => el('div', {}, a, el('small', { class: 'muted' }, b))

const valid = (p) =>
  p?.id &&
  p.owner &&
  Object.hasOwn(states, p.state) &&
  Object.hasOwn(symbols, p.spec?.symbol) &&
  Object.hasOwn(methods, p.spec.spacing) &&
  p.open <= p.spec.grids &&
  p.completed <= p.spec.grids * p.spec.rounds
const check = (v, user) =>
  v.scope === 'platform' &&
  v.owner === user &&
  Array.isArray(v.items) &&
  v.items.length <= 20 &&
  (v.next === null || /^[1-9][0-9]*$/.test(v.next))
function pagination(host, read, trail, next) {
  host.replaceChildren(
    el('span', { class: 'muted' }, '第 ' + (trail.length + 1) + ' 页'),
    button('刷新', () => read(trail), 'btn small'),
    trail.length ? button('上一页', () => read(trail.slice(0, -1)), 'btn small') : nullButton(),
    next ? button('下一页', () => read([...trail, next]), 'btn small') : nullButton()
  )
}
function nullButton() {
  return document.createDocumentFragment()
}
function detail(plan, user, current) {
  const dlg = el('dialog', { class: 'insurance-dialog twap-info grid-info', 'aria-label': '现货网格明细' })
  let version = 0
  const more = el('div', { class: 'row' }),
    summary = el('dl', { class: 'tron-receipt-facts' }),
    body = el('div', { class: 'twap-events grid-events' })
  dlg.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '现货网格明细'),
      button('关闭', () => dlg.close(), 'btn small')
    ),
    summary,
    el('div', { class: 'panel-head' }, el('h3', {}, '执行记录'), more),
    body
  )
  document.body.append(dlg)
  dlg.addEventListener(
    'close',
    () => {
      version++
      dlg.remove()
    },
    { once: true }
  )
  dlg.showModal()
  const fact = (name, value) => [el('dt', {}, name), el('dd', {}, value)]
  async function load(pages) {
    const v = ++version
    const live = () => v === version && current() && dlg.open
    const params = new URLSearchParams({ scope: 'platform', uid: plan.owner, id: plan.id, limit: 20 })
    if (pages.length) params.set('before', pages.at(-1))
    body.replaceChildren(note('正在核对…'))
    try {
      const data = await api('/orders/grid/events?' + params)
      if (!live()) return
      const p = data.plan
      if (
        !check(data, user) ||
        !valid(p) ||
        p.id !== plan.id ||
        p.owner !== plan.owner ||
        p.terms?.id !== p.id ||
        p.terms.owner !== p.owner ||
        !p.totals?.net ||
        !p.totals?.paired ||
        data.items.some(
          (e) =>
            !Object.hasOwn(orders, e.state) ||
            e.cell < 1 ||
            e.cell > p.spec.grids ||
            !['buy', 'sell'].includes(e.side)
        )
      )
        throw Error('委托明细与当前网格不符')
      const s = p.spec
      const qty = (v) =>
        v.quote +
        ' USDT · ' +
        v.base +
        ' ' +
        s.symbol +
        (v.bnbFee !== '0' ? ' · 另付 ' + v.bnbFee + ' BNB' : '')
      summary.replaceChildren(
        ...[
          fact('顾客 UID', p.owner),
          fact('计划编号', p.id),
          fact('现货网格', s.symbol + '/USDT · ' + methods[s.spacing] + ' · ' + s.lower + ' – ' + s.upper),
          fact(
            '执行状态',
            states[p.state] +
              ' · ' +
              p.open +
              ' 笔在挂 · 已配对 ' +
              p.completed +
              ' / ' +
              s.grids * s.rounds +
              ' 轮'
          ),
          fact('每格买 / 卖', p.terms.layout.buyQty + ' / ' + p.terms.layout.sellQty + ' ' + s.symbol),
          fact('冻结资产', p.heldQuote + ' USDT · ' + p.heldBase + ' ' + s.symbol),
          fact('配对净变动', qty(p.totals.paired)),
          fact('全部净变动', qty(p.totals.net)),
          fact('停止区间', (s.stop || '—') + ' / ' + (s.take || '—') + ' USDT'),
          fact(
            '费率版本',
            p.terms.fees.revision +
              ' · 挂单 ' +
              p.terms.fees.makerPpm +
              ' / 吃单 ' +
              p.terms.fees.takerPpm +
              ' ppm'
          ),
          fact('创建时间', at(p.createdMs)),
          fact(p.endedMs ? '结束时间' : '计划到期', at(p.endedMs || p.expiresMs)),
          ...(p.hit ? [fact('触发报价', p.hit.price + ' USDT · ' + at(p.hit.atMs))] : []),
          ...(p.reason ? [fact('结束原因', p.reason + ' · 撤销 ' + p.cancelled + ' 笔')] : [])
        ].flat()
      )
      pagination(more, load, pages, data.next)
      body.replaceChildren(
        table(data.items, [
          ['atMs', '时间（北京）', at],
          ['cell', '档位 / 次序', (v, e) => pair('第 ' + v + ' 格', '第 ' + e.leg + ' 笔')],
          ['side', '方向 / 状态', (v, e) => pair(v === 'buy' ? '买入' : '卖出', orders[e.state])],
          ['price', '限价 / 成交额', (v, e) => pair(v, e.cash + ' USDT')],
          ['quantity', '委托 / 成交', (v, e) => pair(v, e.filled + ' ' + s.symbol)],
          [
            'fee',
            '手续费',
            (v, e) =>
              pair(
                v + ' ' + (e.side === 'buy' ? s.symbol : 'USDT'),
                e.bnbFee !== '0' ? '另付 ' + e.bnbFee + ' BNB' : ''
              )
          ],
          ['order', '委托编号', (v) => el('div', { class: 'twap-ref' }, v)]
        ])
      )
    } catch (e) {
      if (live())
        body.replaceChildren(
          note(e.message),
          button('重试', () => load(pages))
        )
    }
  }
  load([])
  return dlg
}
export function gridDesk(host, user, initial = '') {
  const login = session()
  let live = true,
    version = 0,
    dlg
  const field = (name, value = '') =>
    el('input', { 'aria-label': name, placeholder: name, maxlength: 64, value })
  const select = (name, pairs) =>
    el(
      'select',
      { 'aria-label': name },
      Object.entries(pairs).map(([value, title]) => el('option', { value }, title))
    )
  const uid = field('现货网格顾客 UID', initial),
    id = field('计划编号'),
    market = select('交易对', { '': '全部交易对', ...symbols }),
    state = select('执行状态', { '': '全部状态', true: '运行中', false: '已结束' })
  const form = el(
    'form',
    { class: 'toolbar twap-query grid-query' },
    uid,
    id,
    market,
    state,
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = id.value = market.value = state.value = ''
        load([])
      },
      'btn small'
    )
  )
  const records = el('div', { class: 'twap-records grid-records' }),
    pager = el('div', { class: 'row' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '现货网格'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note('按北京时间核对每格订单和实际交割。净变动分币种统计，未折算持币涨跌与平台返费。'),
      form,
      el('div', { class: 'panel-head' }, el('h3', {}, '网格计划'), pager),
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
      current = () => live && session() === login && v === version
    const q = new URLSearchParams({ scope: 'platform', limit: 20 })
    for (const [k, field] of Object.entries({ uid, id, symbol: market, active: state }))
      if (field.value.trim()) q.set(k, field.value.trim())
    if (pages.length) q.set('before', pages.at(-1))
    records.replaceChildren(note('正在读取…'))
    try {
      const data = await api('/orders/grid?' + q)
      if (!current()) return
      if (
        !check(data, user) ||
        !data.items.every(
          (p) =>
            valid(p) &&
            (!q.has('uid') || p.owner === q.get('uid')) &&
            (!q.has('id') || p.id === q.get('id')) &&
            (!q.has('symbol') || p.spec.symbol === q.get('symbol')) &&
            (!q.has('active') || String(active(p)) === q.get('active'))
        )
      )
        throw Error('查询结果不符合当前范围')
      pagination(pager, load, pages, data.next)
      records.replaceChildren(
        table(
          data.items,
          [
            ['owner', '顾客 / 计划', (v, p) => pair(short(v), short(p.id))],

            [
              'spec',
              '市场 / 价格区间',
              (s) => pair(s.symbol + '/USDT · ' + methods[s.spacing], s.lower + ' – ' + s.upper)
            ],
            ['state', '状态 / 挂单', (v, p) => pair(states[v], p.open + ' / ' + p.spec.grids + ' 格')],
            ['completed', '配对轮数', (v, p) => v + ' / ' + p.spec.grids * p.spec.rounds],
            ['heldQuote', '冻结资产', (v, p) => pair(v + ' USDT', p.heldBase + ' ' + p.spec.symbol)],
            ['createdMs', '创建时间', at]
          ],
          (p) =>
            button(
              '执行明细',
              () => {
                dlg = detail(p, user, current)
              },
              'btn small'
            )
        )
      )
    } catch (e) {
      if (current())
        records.replaceChildren(
          note(e.message),
          button('重试', () => load(pages))
        )
    }
  }
  load([])
  return () => {
    live = false
    reset()
  }
}
