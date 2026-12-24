import { el, button, note, table, beijingTime } from './ui.js'
import { api, session } from './api.js'
import {
  costPeriods,
  feeMarkets,
  feeSymbols,
  feeAssets,
  feeNotes,
  feeOrderLabel,
  feeCostModel,
  feeQuery,
  initialFees
} from '../shared/security/fee-costs.js'

export function feeCostsDialog(initialUid = '', initialOrder = '') {
  const model = feeCostModel()
  const modal = el('dialog', { class: 'insurance-dialog fee-costs-dialog', 'aria-label': '顾客手续费账单' })
  const uid = el('input', {
    placeholder: '账户 UID',
    'aria-label': '账户 UID',
    value: initialUid,
    required: true,
    maxlength: 96
  })
  const order = el('input', {
    placeholder: '指定委托编号（可选）',
    'aria-label': '委托编号',
    value: initialOrder,
    maxlength: 36
  })
  const till = el('input', {
    type: 'date',
    'aria-label': '截至日期',
    max: new Date(Date.now() + 28800000).toISOString().slice(0, 10)
  })
  const choice = (title, values, name) =>
    el(
      'select',
      { 'aria-label': title },
      values.map((v) => el('option', { value: v }, name(v)))
    )
  const days = choice('区间', costPeriods, (v) => v + ' 天')
  const venue = choice('市场', Object.keys(feeMarkets), (v) => (v === 'all' ? '全部市场' : feeMarkets[v]))
  const pair = choice('交易对', feeSymbols, (v) => (v === 'all' ? '全部交易对' : v + '/USDT'))
  const asset = choice('扣费币种', feeAssets, (v) => (v === 'all' ? '全部扣费币种' : v))
  days.value = '30'
  const result = el('div', { class: 'fee-results' })
  const status = el('p', { class: 'muted', role: 'status' })
  let epoch = 0,
    summary = null
  const clear = () => {
    epoch++
    result.replaceChildren()
    summary = null
    status.textContent = ''
    days.disabled = till.disabled = !!order.value.trim()
  }
  const form = el(
    'form',
    {
      class: 'toolbar',
      oninput: clear,
      onchange: clear,
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    uid,
    order,
    days,
    el('label', {}, '截至 ', till),
    venue,
    pair,
    asset,
    el('button', { class: 'btn small', type: 'submit' }, '查账单'),
    button(
      '清除委托',
      () => {
        order.value = ''
        clear()
        if (uid.value.trim()) search()
      },
      'btn small'
    )
  )
  function search() {
    clear()
    const f = {
      ...initialFees(uid.value.trim(), order.value.trim()),
      days: Number(days.value),
      end: till.value,
      market: venue.value,
      symbol: pair.value,
      asset: asset.value
    }
    if (!f.owner) {
      status.textContent = '请输入顾客 UID'
      return
    }
    read(f, [])
  }
  function receipt(r) {
    const paid = r.pending ? '暂扣' : '实付'
    return el(
      'details',
      {},
      el('summary', {}, '费用凭证'),
      el(
        'div',
        { class: 'fee-evidence' },
        '委托 ' + r.order,
        ' · 费率版本 #' + r.revision,
        el('br'),
        '标准费 ' +
          r.standardFee +
          ' ' +
          r.standardAsset +
          ' · ' +
          r.ratePpm +
          ' ppm · 上笔结余 ' +
          r.carryIn +
          '/1000000 最小单位',
        el('br'),
        paid +
          ' ' +
          r.paid +
          ' ' +
          r.asset +
          ' · 减免 ' +
          r.waived +
          ' ' +
          r.standardAsset +
          (r.bnbState
            ? ' · BNB ' + { pending: '待结算', applied: '已抵扣', standard: '按原币结算' }[r.bnbState]
            : ''),
        el('br'),
        'XLAN 变动 ' + r.xlanDelta,
        [
          ['xlan', 'XLAN'],
          ['vip', 'VIP'],
          ['friend', '好友']
        ].map(([k, label]) => {
          const id = r[(k === 'friend' ? 'invite' : k) + 'Id']
          return id ? el('div', {}, label + ' 返还 ' + r[k + 'Refund'] + ' ' + r.asset + ' · ' + id) : null
        }),
        button(
          '仅查本单',
          () => {
            order.value = r.order
            venue.value = pair.value = asset.value = 'all'
            search()
          },
          'btn small'
        )
      )
    )
  }
  async function read(f, trail) {
    const id = ++epoch,
      auth = session(),
      before = trail.at(-1) || ''
    status.textContent = '正在读取账单…'
    try {
      const r = await api(feeQuery(f, before, true))
      if (!modal.open || id !== epoch || auth !== session()) return
      if (!model.valid(r, f, before, summary)) throw Error('账单金额或账户范围不符，请重新查询')
      if (!before) summary = r.summary
      const period = r.filters.period
      const next = period ? { ...f, end: period.end } : f
      status.textContent =
        f.owner +
        ' · ' +
        (period ? period.start + ' 至 ' + period.end + ' 北京时间' : '指定委托全部成交') +
        ' · 获得 ' +
        summary.earned +
        ' XLAN · 消耗 ' +
        summary.spent +
        ' XLAN'
      result.replaceChildren(
        table(summary.currencies, [
          ['asset', '扣费币种'],
          ['count', '笔数'],
          ['paid', '实付'],
          ['waived', '减免'],
          ['xlanRefund', 'XLAN 返还'],
          ['vipRefund', 'VIP 返费'],
          ['friendRefund', '好友返费'],
          ['net', '净支出'],
          ['makerNet', '挂单净额'],
          ['takerNet', '吃单净额'],
          ['provisional', '暂扣', (v, c) => (c.pending ? v + '（' + c.pending + ' 笔）' : '—')]
        ]),
        el('h3', {}, '成交明细'),
        table(
          r.items,
          [
            ['atMs', '成交时间', beijingTime],
            ['fill', '成交编号', (v) => '#' + v],
            ['symbol', '交易对', (v) => v + '/USDT'],
            ['market', '类型', (_, r) => feeOrderLabel(r)],
            ['quantity', '数量 / 成交价', (v, r) => v + ' / ' + r.price],
            [
              'paid',
              '实付 / 返还',
              (v, r) =>
                r.pending ? '暂扣 ' + v + ' ' + r.asset : v + ' / ' + model.refund(r) + ' ' + r.asset
            ],
            ['net', '净支出', (v, r) => (r.pending ? '待结算' : v + ' ' + r.asset)]
          ],
          receipt
        ),
        el(
          'div',
          { class: 'toolbar' },
          trail.length ? button('上一页', () => read(next, trail.slice(0, -1)), 'btn small') : null,
          '第 ' + (trail.length + 1) + ' 页',
          r.next ? button('下一页', () => read(next, [...trail, r.next]), 'btn small') : null
        )
      )
    } catch (e) {
      if (id === epoch && modal.open) status.textContent = e.message
    }
  }
  modal.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '顾客手续费账单'),
      button('关闭', () => modal.close(), 'btn small')
    ),
    note(feeNotes + ' 指定委托时不限日期。'),
    form,
    status,
    result
  )
  modal.onclose = () => {
    epoch++
    modal.remove()
  }
  document.body.append(modal)
  modal.showModal()
  if (initialUid) search()
  else uid.focus()
}
