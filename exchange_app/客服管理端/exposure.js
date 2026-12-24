import { api } from './api.js'
import { el, button, note, table, beijingTime } from './ui.js'
import {
  exposureMarkets,
  exposureFilters,
  exposureLevel,
  exposureName,
  exposureRules,
  exposureLeverage,
  exposureSigned as signed,
  exposureLabel,
  exposureInput,
  exposureBody,
  exposureModel
} from '../shared/security/exposure.js'

export function exposureDialog(actor, owner, current) {
  const dialog = el('dialog', {
    class: 'insurance-dialog twap-info day-history desk-exposure',
    'aria-label': '合约风险总览'
  })
  const model = exposureModel()
  const bar = (...items) => el('div', { class: 'toolbar' }, items)
  const small = (t, fn, on = false) => button(t, fn, 'btn small' + (on ? ' primary' : ''))
  const menu = (label, entries) =>
    el(
      'select',
      { 'aria-label': label },
      entries.map(([value, name]) => el('option', { value }, name))
    )
  const mode = menu('试算方式', [
    ['current', '当前风险'],
    ['move', '按涨跌幅'],
    ['price', '指定标记价']
  ])
  const market = menu(
    '试算交易对',
    exposureMarkets.map((s) => [s, s])
  )
  const amount = el('input', { 'aria-label': '假设值', maxlength: '20', autocomplete: 'off' })
  const apply = small('试算', submit, true)
  const problem = el('span', { role: 'alert' })
  const results = el('div', { class: 'stack risk-results', 'aria-live': 'polite' })
  let version = 0,
    expiry,
    scenario = null
  function controls() {
    const exact = mode.value === 'price',
      now = mode.value === 'current'
    market.hidden = !exact
    amount.hidden = apply.hidden = now
    amount.value = ''
    problem.textContent = ''
    amount.placeholder = exact ? '标记价 (USDT)' : '涨跌幅 (%)'
    if (now && dialog.open) submit()
  }
  function submit() {
    try {
      scenario = exposureInput(mode.value, amount.value, market.value)
      read()
    } catch (e) {
      problem.textContent = e.message
    }
  }
  mode.onchange = controls
  amount.onkeydown = (e) => {
    if (e.key === 'Enter') submit()
  }
  controls()
  function summary(data) {
    const t = data.total
    const pair = (k, v) => el('div', {}, el('span', {}, k), el('strong', {}, v ?? '—'))
    function stats(title, m) {
      return el(
        'div',
        { class: 'customer-equity' },
        pair(title + '浮动盈亏', signed(m?.pnl)),
        pair('名义价值', m?.notional),
        pair('净敞口', signed(m?.net)),
        pair('维持保证金', m?.maintenance),
        pair('预警', m?.warning),
        pair('本人触线', m?.critical),
        pair('对手触线', m?.paired)
      )
    }
    return [
      note(
        exposureLabel(data.scenario) +
          ' · ' +
          beijingTime(data.asOfMs) +
          ' · ' +
          t.count +
          ' 笔 · 保证金 ' +
          t.margin +
          ' USDT' +
          (data.restricted ? ' · 账户操作受限' : '')
      ),
      ...(t.unpriced ? [note(t.unpriced + ' 笔缺少有效报价，暂不合计风险与盈亏')] : []),
      stats('当前', t.live),
      ...(data.scenario ? [stats('试算', t.trial)] : [])
    ]
  }
  function build(data) {
    const d = data.detail
    const open = (detail) => read(detail, data.snapshot)
    const compare = (r, render) => {
      const renderOne = (m) => (m ? render(m) : '—')
      return renderOne(r.live) + (data.scenario ? ' → ' + renderOne(r.trial) : '')
    }
    const nodes = summary(data)
    if (
      data.scenario?.kind === 'price' &&
      data.total.count &&
      !data.groups.some((g) => g.symbol === data.scenario.symbol)
    )
      nodes.push(note('未持有 ' + data.scenario.symbol + ' 合约，其余交易对按当前报价试算。'))
    if (!data.total.count) return [...nodes, note('当前没有未平仓合约')]
    if (data.scenario) nodes.push(note('箭头左侧为当前值，右侧为试算值。仅作估算，不发送交易指令。'))
    if (!d) {
      nodes.push(
        table(
          data.groups,
          [
            ['symbol', '交易对与方向', (_, g) => el('div', {}, exposureName(g), note(exposureLeverage(g)))],
            ['entry', '开仓均价'],
            ['quantity', '持仓量'],
            ['available', '可平 / 占用', (v, g) => v + ' / ' + g.locked],
            ['margin', '保证金'],
            [
              'mark',
              '标记价',
              (v, g) => (data.scenario ? (v ?? '—') + ' → ' + (g.assumed ?? '—') : (v ?? '—'))
            ],
            ['live', '浮动盈亏', (_, g) => compare(g, (m) => signed(m.pnl))],
            [
              'trial',
              '预警 / 本人触线 / 对手触线',
              (_, g) => compare(g, (m) => [m.warning, m.critical, m.paired].join(' / '))
            ]
          ],
          (g) => small('逐笔风险', () => open({ symbol: g.symbol, side: g.side, filter: 'all', page: 0 }))
        )
      )
      return nodes
    }
    const group = data.groups.find((g) => g.symbol === d.symbol && g.side === d.side)
    nodes.push(
      bar(
        small('返回持仓分布', () => open(null)),
        el('strong', {}, exposureName(group)),
        note('标记价 ' + (group.mark ?? '—') + (data.scenario ? ' → ' + (group.assumed ?? '—') : '')),
        note((data.scenario ? '试算筛选' : '当前筛选') + ' · ' + data.matches + ' 笔')
      )
    )
    nodes.push(
      bar(
        ...Object.entries(exposureFilters).map(([k, v]) =>
          small(v, () => open({ ...d, filter: k, page: 0 }), k === d.filter)
        )
      )
    )
    const metric = (label, view) => ['live', label, (_, l) => compare(l, view)]
    nodes.push(
      table(data.items, [
        [
          'id',
          '仓位 / 杠杆',
          (id, r) =>
            el(
              'details',
              {},
              el('summary', {}, id.slice(0, 8) + ' · ' + (r.leverage ? r.leverage + '×' : '历史仓')),
              el('div', {}, id),
              note(beijingTime(r.created * 1000)),
              note('预警价 ' + (r.warningPrice ?? '—') + ' · 强平价 ' + (r.boundary ?? '—')),
              note('风险权益 ' + compare(r, (m) => m.equity)),
              note('维持保证金 ' + compare(r, (m) => m.maintenance))
            )
        ],
        ['entry', '开仓价'],
        ['quantity', '持仓 / 占用', (v, r) => v + ' / ' + r.locked],
        ['margin', '保证金'],
        metric('浮动盈亏', (m) => signed(m.pnl)),
        metric('维持保证金率', (m) => (m.ratio === null ? '权益非正' : m.ratio + '%')),
        metric('本人风险', (m) => exposureLevel[m.level]),
        metric('对手触线', (m) => (m.paired ? '是' : '否'))
      ])
    )
    nodes.push(
      bar(
        d.page ? small('上一页', () => open({ ...d, page: d.page - 1 })) : null,
        note('第 ' + (d.page + 1) + ' 页'),
        data.more ? small('下一页', () => open({ ...d, page: d.page + 1 })) : null
      )
    )
    return nodes
  }
  async function read(detail = null, snapshot = null) {
    const n = ++version,
      q = exposureBody(scenario, detail, snapshot, owner),
      start = Date.now()
    const live = () => current() && dialog.open && n === version
    clearTimeout(expiry)
    problem.textContent = ''
    results.replaceChildren(note('正在核对持仓…'))
    try {
      const data = await api('/positions/exposure', 'POST', q)
      if (!live()) return
      if (!model.valid(data, q, actor)) throw Error('持仓或顾客身份不符，请刷新核对')
      const ttl = data.validUntilMs - data.serverMs - Math.max(0, Date.now() - start)
      const expire = () => results.replaceChildren(note('快照已到期，请刷新后查看'))
      if (ttl <= 0) return expire()
      results.replaceChildren(...build(data))
      expiry = setTimeout(() => {
        if (live()) expire()
      }, ttl)
    } catch (e) {
      if (live())
        results.replaceChildren(
          note(e.message),
          small('重新读取', () => read())
        )
    }
  }
  dialog.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '合约风险总览'),
      bar(
        small('刷新', () => read()),
        small('关闭', () => dialog.close())
      )
    ),
    note('顾客 ' + owner + ' · 只读 · 金额单位 USDT'),
    bar(mode, market, amount, apply, problem),
    results,
    el('details', {}, el('summary', {}, '计算规则'), exposureRules.map(note))
  )
  document.body.append(dialog)
  dialog.addEventListener(
    'close',
    () => {
      version++
      clearTimeout(expiry)
      dialog.remove()
    },
    { once: true }
  )
  dialog.showModal()
  read()
  return dialog
}
