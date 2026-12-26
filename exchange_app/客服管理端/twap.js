import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { ledgerAudit } from './ledger.js'

const markets = { spot: '现货', margin: '逐仓杠杆', futures: '永续合约' }
const states = {
  running: '执行中',
  paused: '已暂停',
  cancelled: '已取消',
  stopped: '已停止',
  filled: '全部成交',
  partial: '部分成交',
  expired: '未成交'
}
const ops = {
  pause: '暂停',
  resume: '恢复',
  cancel: '用户结束',
  stop: '系统停止',
  missed: '错过执行',
  blocked: '自动暂停',
  slice: '限价 IOC'
}
const active = (p) => p.state === 'running' || p.state === 'paused'
const side = (s) =>
  s.market === 'futures'
    ? s.contract
      ? s.side === 'buy'
        ? '平空'
        : '平多'
      : (s.side === 'buy' ? '开多' : '开空') + ' ' + s.leverage + '×'
    : s.side === 'buy'
      ? '买入'
      : '卖出'
const at = (v) => (v ? beijingTime(v).replace(' 北京时间', '') : '—')
const short = (s) => s.slice(0, 8) + '…' + s.slice(-6)
const pair = (a, b) => el('div', {}, a, el('small', { class: 'muted' }, b))
const valid = (r) =>
  r?.terms?.id === r.id &&
  r.terms.owner === r.owner &&
  Object.hasOwn(states, r.state) &&
  Object.hasOwn(markets, r.terms.spec.market) &&
  r.done <= r.terms.spec.parts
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
  const dlg = el('dialog', { class: 'insurance-dialog twap-info', 'aria-label': '分时委托明细' })
  let version = 0
  const more = el('div', { class: 'row' }),
    summary = el('dl', { class: 'tron-receipt-facts' }),
    body = el('div', { class: 'twap-events' })
  dlg.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '分时委托明细'),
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
      const data = await api('/orders/twap/events?' + params)
      if (!live()) return
      const p = data.plan
      if (
        !check(data, user) ||
        !valid(p) ||
        p.id !== plan.id ||
        p.owner !== plan.owner ||
        data.items.some((e) => !Object.hasOwn(ops, e.action) || e.revision > p.revision)
      )
        throw Error('明细与当前计划不符')
      const t = p.terms,
        s = t.spec
      summary.replaceChildren(
        ...[
          fact('顾客 UID', p.owner),
          fact('计划编号', p.id),
          fact('市场', markets[s.market] + ' · ' + s.symbol + '/USDT · ' + side(s)),
          fact('状态', states[p.state] + ' · 已执行 ' + p.done + '/' + s.parts + ' 期'),
          fact('限价', s.price + ' USDT'),
          fact(
            '累计成交',
            p.filled + ' / ' + s.quantity + ' ' + s.symbol + ' · 均价 ' + (p.average || '—') + ' USDT'
          ),
          fact('成交金额', p.amount + ' USDT'),
          fact('执行间隔', s.interval + ' 秒 · 延迟 ' + s.delay + ' 秒'),
          fact('未成交余量', (s.carry ? '顺延' : '不顺延') + (s.autoRepay ? ' · 成交后自动还款' : '')),
          fact('吃单费率', t.fees.takerPpm / 10000 + '% · 第 ' + t.fees.revision + ' 版'),
          fact('开始申请', at(p.createdMs)),
          fact(p.state === 'paused' ? '暂停到期' : '下次执行', at(p.nextMs)),
          ...(s.contract ? [fact('只减仓合约', s.contract)] : []),
          ...(p.reason ? [fact('说明', p.reason)] : [])
        ].flat()
      )
      pagination(more, load, pages, data.next)
      body.replaceChildren(
        table(data.items, [
          ['atMs', '时间（北京）', at],
          [
            'action',
            '动作',
            (v, r) =>
              ops[v] +
              (v === 'slice' ? ' · 第 ' + r.first + ' 期' : v === 'missed' ? ' · ' + r.count + ' 期' : '')
          ],
          ['quantity', '委托 / 成交', (v, r) => (r.order ? v + ' / ' + r.filled : '—')],
          ['average', '均价 (USDT)'],
          ['amount', '成交金额 (USDT)'],
          [
            'order',
            '委托编号 / 原因',
            (v, r) => el('div', { class: 'twap-ref' }, v || '', r.note ? note(r.note) : null)
          ]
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
export function twapDesk(host, user, initial = '') {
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
  const uid = field('分时委托顾客 UID', initial),
    id = field('计划编号'),
    market = select('交易市场', { '': '全部市场', ...markets }),
    state = select('执行状态', { '': '全部状态', true: '进行中和暂停', false: '已结束' })
  const form = el(
    'form',
    { class: 'toolbar twap-query' },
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
  const records = el('div', { class: 'twap-records' }),
    pager = el('div', { class: 'row' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, 'TWAP 分时委托'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note('按北京时间核对顾客计划、实际子单和均价。暂停、恢复和结束仅由顾客本人操作。'),
      form,
      el('div', { class: 'panel-head' }, el('h3', {}, '分时计划'), pager),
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
    for (const [k, field] of Object.entries({ uid, id, market, active: state }))
      if (field.value.trim()) q.set(k, field.value.trim())
    if (pages.length) q.set('before', pages.at(-1))
    records.replaceChildren(note('正在读取…'))
    try {
      const data = await api('/orders/twap?' + q)
      if (!current()) return
      if (
        !check(data, user) ||
        !data.items.every(
          (p) =>
            valid(p) &&
            (!q.has('uid') || p.owner === q.get('uid')) &&
            (!q.has('id') || p.id === q.get('id')) &&
            (!q.has('market') || p.terms.spec.market === q.get('market')) &&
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
              'terms',
              '市场 / 方向',
              (t) => pair(t.spec.symbol + '/USDT', markets[t.spec.market] + ' · ' + side(t.spec))
            ],
            ['state', '状态 / 进度', (v, p) => pair(states[v], p.done + ' / ' + p.terms.spec.parts + ' 期')],
            ['filled', '成交 / 总量', (v, p) => v + ' / ' + p.terms.spec.quantity],
            ['average', '均价 / 限价', (v, p) => pair(v || '—', p.terms.spec.price + ' USDT')],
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
