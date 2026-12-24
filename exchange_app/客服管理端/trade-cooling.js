import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { ledgerAudit, walletHistory } from './ledger.js'

const name = (m) => (m === 'futures' ? '合约开仓' : '杠杆借款')
const short = (id) => el('span', { title: id }, id.slice(0, 8) + '…' + id.slice(-5))
const pair = (one, two) => el('div', {}, one, el('small', { class: 'muted' }, two))
const valid = (r) =>
  ['margin', 'futures'].includes(r.market) &&
  [1, 3, 7, 30].includes(r.days) &&
  r.untilMs - r.startedMs === r.days * 86400000 &&
  r.kind === 'trade_cooling' &&
  r.impact
const at = (t) => beijingTime(t).replace(' 北京时间', '')

function detail(r, live) {
  const dlg = el('dialog', { class: 'insurance-dialog cooling-info', 'aria-label': '交易冷静期回执' })
  const add = (key, value) => [el('dt', {}, key), el('dd', {}, value)]
  const futures = r.market === 'futures',
    i = r.impact
  const pager = el('div', { class: 'row' }),
    items = el('div', { class: 'cooling-orders' })
  dlg.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '交易冷静期回执'),
      button('关闭', () => dlg.close(), 'btn small')
    ),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      add('顾客 UID', r.owner),
      add('回执编号', r.id),
      add('暂停范围', name(r.market) + ' · ' + r.days + ' 天'),
      add('开始', beijingTime(r.startedMs)),
      add('结束', beijingTime(r.untilMs)),
      futures ? add('撤单数量', '开仓委托 ' + i.orders + ' 笔 · 条件开仓 ' + i.conditions + ' 笔') : null,
      i.twap?.length ? add('结束分时开仓',i.twap.map(v=>v[1]+' · '+v[0]).join('，')) : null,
      futures ? add('合约解冻', i.release + ' USDT' + (r.movement ? ' · 流水 #' + r.movement : '')) : null
    ),
    note(
      futures
        ? '保留持仓、已生效的止盈止损和减仓委托。暂停增加杠杆或取回仓位保证金。'
        : '仅暂停新增逐仓借款，已有借款继续计息，可还款、划转和使用自有资金。'
    ),
    note('规则由顾客本人确认，无法提前解除。')
  )
  if (i.orders + i.conditions > 0) {
    dlg.append(el('div', { class: 'panel-head' }, el('h3', {}, '已撤回的开仓委托和条件'), pager), items)
  }
  document.body.append(dlg)
  dlg.addEventListener('close', () => dlg.remove(), { once: true })
  dlg.showModal()
  let version = 0
  async function read(pages) {
    const q = new URLSearchParams({ scope: 'platform', reference: r.id, limit: 20 })
    if (pages.length) q.set('after', pages.at(-1))
    const v = ++version
    const current = () => live() && dlg.open && v === version
    items.replaceChildren(note('正在核对撤单明细…'))
    pager.replaceChildren()
    try {
      const p = await api('/trading/cooling/items?' + q)
      if (!current()) return
      if (p.owner !== r.owner || p.reference !== r.id || !Array.isArray(p.items) || p.items.length > 20)
        throw Error('撤单明细与回执不符')
      items.replaceChildren(
        table(p.items, [
          ['symbol', '合约 / 方向', (s, x) => pair(s + '/USDT', x.side === 'buy' ? '开多' : '开空')],
          [
            'kind',
            '委托类型',
            (k, x) => (k === 'order' ? '开仓限价' : x.state === 'armed' ? '条件开仓' : '待执行的开仓条件')
          ],
          ['quantity', '撤回数量'],
          ['price', '限价 / 触发价'],
          ['held', '解冻 USDT'],
          ['id', '原委托编号']
        ])
      )
      if (pages.length) pager.append(button('上一页', () => read(pages.slice(0, -1)), 'btn small'))
      pager.append('第 ' + (pages.length + 1) + ' 页')
      if (p.next) pager.append(button('下一页', () => read([...pages, p.next]), 'btn small'))
    } catch (e) {
      if (current())
        items.replaceChildren(
          el('p', { class: 'bad' }, e.message),
          button('重试', () => read(pages), 'btn small')
        )
    }
  }
  if (i.orders + i.conditions > 0) read([])
  return dlg
}

export function coolingDesk(host, admin, initial = '') {
  const login = session()
  let live = true,
    id = 0,
    dlg
  const owner = el('input', {
    'aria-label': '冷静期顾客 UID',
    placeholder: '顾客 UID',
    maxlength: 96,
    value: initial
  })
  const reference = el('input', { 'aria-label': '冷静期回执编号', placeholder: '回执编号', maxlength: 96 })
  const market = el(
    'select',
    { 'aria-label': '限制范围' },
    ['', 'futures', 'margin'].map((value) => el('option', { value }, value ? name(value) : '全部范围'))
  )
  const active = el('input', { type: 'checkbox' })
  const form = el(
    'form',
    { class: 'toolbar cooling-query' },
    owner,
    reference,
    market,
    el('label', { class: 'row' }, active, '只看生效中'),
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        owner.value = reference.value = market.value = ''
        active.checked = false
        read([])
      },
      'btn small'
    )
  )
  const pager = el('div', { class: 'row' }),
    records = el('div', { class: 'cooling-records' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '交易冷静期'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note(
        '顾客自主设置，所有设备共用。按北京时间显示，期满自动解除。可核对申请和撤单，无法代为启用或提前恢复。'
      ),
      form,
      el('div', { class: 'panel-head' }, el('h3', {}, '冷静期记录'), pager),
      records
    )
  )
  function reset() {
    ++id
    pager.replaceChildren()
    records.replaceChildren()
    dlg?.close()
  }
  form.oninput = reset
  form.onsubmit = (e) => {
    e.preventDefault()
    read([])
  }
  async function read(pages) {
    reset()
    const v = id
    const current = () => live && session() === login && v === id
    const q = new URLSearchParams({ scope: 'platform', limit: 20 })
    if (owner.value.trim()) q.set('uid', owner.value.trim())
    if (reference.value.trim()) q.set('reference', reference.value.trim())
    if (market.value) q.set('market', market.value)
    if (active.checked) q.set('active', 'true')
    if (pages.length) q.set('before', pages.at(-1))
    records.replaceChildren(note('正在读取记录…'))
    try {
      const p = await api('/trading/cooling?' + q)
      if (!current()) return
      if (
        p.scope !== 'platform' ||
        p.owner !== admin ||
        !Array.isArray(p.items) ||
        !Number.isSafeInteger(p.serverMs) ||
        !p.items.every(
          (r) =>
            valid(r) &&
            (!q.has('uid') || q.get('uid') === r.owner) &&
            (!q.has('market') || q.get('market') === r.market) &&
            (!q.has('reference') || q.get('reference') === r.id) &&
            (!q.has('active') || p.serverMs < r.untilMs)
        )
      )
        throw Error('记录和查询条件不一致')
      records.replaceChildren(
        table(
          p.items,
          [
            ['market', '范围 / 时长', (m, r) => pair(name(m), r.days + ' 天')],
            ['owner', '顾客 / 回执编号', (k, r) => pair(short(k), short(r.id))],
            ['startedMs', '开始 / 结束（北京）', (ms, r) => pair(at(ms), at(r.untilMs))],
            [
              'untilMs',
              '状态',
              (ms) =>
                el(
                  'span',
                  { class: ms > p.serverMs ? 'badge' : 'muted' },
                  ms > p.serverMs ? '生效中' : '已结束'
                )
            ],
            [
              'impact',
              '开仓单 / 条件单',
              (i, r) => (r.market === 'futures' ? i.orders + ' / ' + i.conditions : '—')
            ],
            ['movement', '解冻 USDT', (_, r) => (r.market === 'futures' ? r.impact.release : '—')]
          ],
          (r) => [
            button(
              '查看回执',
              () => {
                if (current()) dlg = detail(r, current)
              },
              'btn small'
            ),
            r.movement
              ? button('合约流水', () => walletHistory(r.owner, 'futures', 'USDT'), 'btn small')
              : null
          ]
        )
      )
      pager.append(note('截至 ' + at(p.serverMs)))
      if (pages.length) pager.append(button('上一页', () => read(pages.slice(0, -1)), 'btn small'))
      pager.append('第 ' + (pages.length + 1) + ' 页')
      if (p.next) pager.append(button('下一页', () => read([...pages, p.next]), 'btn small'))
      pager.append(button('刷新', () => read(pages), 'btn small'))
    } catch (e) {
      if (current())
        records.replaceChildren(
          el('div', { class: 'bad' }, e.message),
          button('重试', () => read(pages), 'btn small')
        )
    }
  }
  read([])
  return () => {
    live = false
    reset()
  }
}
