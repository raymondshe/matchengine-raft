import { api, session } from './api.js'
import { el, button, table, note } from './ui.js'
import { walletHistory } from './ledger.js'

const amount = (n) =>
  el(
    'span',
    { class: n === '0' ? 'muted' : n.startsWith('-') ? 'bad' : 'pnl-profit' },
    n === '0' || n.startsWith('-') ? n : '+' + n
  )
const clock = (sec, z) =>
  new Date((sec + (z === 'UTC' ? 0 : 28800)) * 1000).toISOString().slice(0, 19).replace('T', ' ')
const makeSelect = (label, items) =>
  el(
    'select',
    { 'aria-label': label },
    Object.entries(items).map(([value, name]) => el('option', { value }, name))
  )
const pair = (v, w) => el('div', {}, v, el('small', {}, w))
const categories = {
  cash: '全部收支',
  income: '计入盈亏',
  commission: '手续费',
  settlement: '盈亏结算',
  insurance: '保险基金',
  funding: '资金费',
  transfer: '划转',
  margin: '冻结及释放',
  all: '全部流水'
}
function metric(title, n, low) {
  return el(
    'div',
    { class: 'metric' },
    el('small', {}, title),
    el('strong', { class: 'metric-value' }, n),
    el('small', {}, low)
  )
}
function details(r, day, isLive) {
  const dlg = el('dialog', { class: 'insurance-dialog pnl-dialog', 'aria-label': '当日合约流水' })
  const rows = el('div', {}),
    pager = el('div', { class: 'row' }),
    filter = makeSelect('筛选当日流水', categories)
  let version = 0
  dlg.addEventListener('close', () => dlg.remove(), { once: true })
  dlg.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, day.day + ' · ' + r.asset + ' 合约流水'),
      button('关闭', () => dlg.close(), 'btn small')
    ),
    note('顾客 ' + r.owner + ' · ' + r.zone + ' · 截至 ' + clock(r.at, r.zone)),
    el(
      'div',
      { class: 'pnl-kpis' },
      metric('期初余额', day.opening, '期末 ' + day.closing),
      metric('净盈亏', amount(day.pnl), '手续费 ' + day.commission),
      metric('冻结 / 释放', day.reserved + ' / ' + day.released, '期末冻结 ' + day.held),
      metric('净划入', amount(day.netTransfer), '划入 ' + day.inflow + ' · 划出 ' + day.outflow)
    ),
    el('div', { class: 'panel-head' }, filter, pager),
    rows
  )
  document.body.append(dlg)
  dlg.showModal()
  if (!day.incomeCount && !day.transferCount) filter.value = 'margin'
  filter.onchange = () => read([])
  async function read(pages) {
    const id = ++version,
      category = filter.value
    const q = new URLSearchParams({
      scope: 'platform',
      uid: r.owner,
      asset: r.asset,
      day: day.day,
      zone: r.zone,
      snapshot: day.snapshot,
      category,
      limit: '15'
    })
    if (pages.length) q.set('before', pages.at(-1))
    rows.replaceChildren(note('正在读取流水…'))
    pager.replaceChildren()
    const valid = () => dlg.open && id === version && isLive()
    try {
      const result = await api('/positions/pnl/entries?' + q)
      if (!valid()) return
      if (
        result.owner !== r.owner ||
        result.zone !== r.zone ||
        result.asset !== r.asset ||
        result.day !== day.day ||
        result.snapshot !== day.snapshot ||
        result.category !== category ||
        !Array.isArray(result.items)
      )
        throw Error('该日流水与所选账户或账期不符')
      const cols = [
        ['created', '时间 / 流水号', (x, v) => pair(clock(x, r.zone).slice(11), '#' + v.seq)],
        ['reason', '入账原因', (x, v) => pair(x, v.symbol ? v.symbol + '/USDT' : '合约账户')],
        ['amount', '净变动', amount],
        ['freeDelta', '可用 / 冻结变动', (x, v) => pair(amount(x), amount(v.heldDelta))],
        ['free', '变动后余额', (x, v) => pair('可用 ' + x, '冻结 ' + v.held)],
        ['ref', '关联号 / 本人委托', (x, v) => pair(x, v.order || v.liquidation || '')]
      ]
      rows.replaceChildren(table(result.items, cols))
      if (pages.length) pager.append(button('上一页', () => read(pages.slice(0, -1)), 'btn small'))
      pager.append('第 ' + (pages.length + 1) + ' 页')
      if (result.next) pager.append(button('下一页', () => read([...pages, result.next]), 'btn small'))
    } catch (e) {
      if (valid())
        rows.replaceChildren(
          el('p', { class: 'bad' }, e.message),
          button('重试', () => read(pages), 'btn small')
        )
    }
  }
  read([])
  return dlg
}

export function pnlDesk(host, initial = '') {
  const login = session()
  let live = true,
    version = 0,
    dlg
  const uid = el('input', {
    placeholder: '输入完整顾客 UID',
    'aria-label': '顾客 UID',
    maxlength: 96,
    value: initial,
    required: true
  })
  const asset = makeSelect('合约账户币种', { USDT: 'USDT', BNB: 'BNB' })
  const zone = makeSelect('结算时区', { 'UTC+8': '北京时间', UTC: 'UTC' })
  const period = makeSelect('合约账期', {
    month: '本月',
    '7d': '近 7 天',
    '30d': '近 30 天',
    '90d': '近 90 天',
    custom: '自选日期'
  })
  const start = el('input', { type: 'date', 'aria-label': '起始日期', min: '1970-01-01' }),
    end = el('input', { type: 'date', 'aria-label': '结束日期' })
  const range = el('div', { class: 'row' }, start, '至', end)
  const form = el(
    'form',
    { class: 'toolbar pnl-query' },
    uid,
    asset,
    zone,
    period,
    range,
    el('button', { type: 'submit', class: 'btn primary small' }, '查询')
  )
  const result = el('div', { class: 'pnl-results' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el('h2', {}, '合约盈亏分析'),
      note('按到账时间核对单个顾客的合约钱包。USDT 和 BNB 各自统计，划转、冻结及浮动盈亏均不计入净盈亏。'),
      form
    ),
    result
  )
  function reset() {
    ++version
    dlg?.close()
    result.replaceChildren()
    range.hidden = period.value !== 'custom'
    start.required = end.required = !range.hidden
    start.disabled = end.disabled = range.hidden
  }
  form.oninput = reset
  form.onchange = reset
  form.onsubmit = (e) => {
    e.preventDefault()
    read()
  }
  reset()
  async function read() {
    reset()
    const id = version
    const valid = () => id === version && live && session() === login
    const user = uid.value.trim(),
      currency = asset.value,
      clockZone = zone.value
    if (!user) {
      result.append(note('请填写顾客 UID'))
      return
    }
    const q = new URLSearchParams({ scope: 'platform', uid: user, asset: currency, zone: clockZone })
    if (period.value === 'custom') {
      q.set('start', start.value)
      q.set('end', end.value)
    } else q.set('period', period.value)
    result.append(note('正在核对期初、期末及逐笔流水…'))
    try {
      const r = await api('/positions/pnl?' + q)
      if (!valid()) return
      if (
        r.owner !== user ||
        r.asset !== currency ||
        r.zone !== clockZone ||
        !Array.isArray(r.days) ||
        !r.totals ||
        r.days.length > 92 ||
        r.days[0]?.day !== r.start ||
        r.days.at(-1)?.day !== r.end
      )
        throw Error('账户或日期不符，请重新查询')
      start.value = r.start
      end.value = r.end
      const t = r.totals
      const kpis = el(
        'div',
        { class: 'pnl-kpis' },
        metric(
          '净盈亏 · ' + currency,
          amount(t.pnl),
          '收益率 ' + (t.returnPct === null ? '—' : t.returnPct + '%')
        ),
        metric('期末余额', t.closing, '期初 ' + t.opening + ' · 期末冻结 ' + t.held),
        metric('净划入', amount(t.netTransfer), '划入 ' + t.inflow + ' · 划出 ' + t.outflow),
        metric('盈亏收支', t.incomeCount + ' 笔', '盈利 ' + r.profitDays + ' 天 · 亏损 ' + r.lossDays + ' 天')
      )
      const cols = [
        ['day', '入账日期'],
        ['pnl', '每日 / 累计', (x, d) => pair(amount(x), amount(d.cumulative))],
        ['settled', '已结算盈亏', amount],
        ['commission', '实扣手续费'],
        ['fundingIn', '资金费收 / 支', (x, d) => x + ' / ' + d.fundingOut],
        ['insurance', '保险赔付'],
        ['netTransfer', '净划入', amount],
        ['closing', '期末 / 冻结', (x, d) => pair(x, d.held)],
        ['incomeCount', '收支 / 划转', (x, d) => x + ' / ' + d.transferCount]
      ]
      const list = el('div', { class: 'pnl-history' })
      const active = el('input', { type: 'checkbox', checked: true })
      function display() {
        const days = [...r.days].reverse().filter((day) => !active.checked || day.snapshot)
        list.replaceChildren(
          table(days, cols, (d) =>
            d.snapshot
              ? button(
                  '当日流水',
                  () => {
                    if (valid()) dlg = details(r, d, valid)
                  },
                  'btn small'
                )
              : '—'
          )
        )
      }
      active.onchange = display
      display()
      result.replaceChildren(
        kpis,
        el(
          'section',
          { class: 'panel' },
          el(
            'div',
            { class: 'panel-head' },
            el('h2', {}, r.start + ' — ' + r.end + ' · ' + r.zone),
            el(
              'div',
              { class: 'row' },
              el('label', { class: 'row' }, active, '只看有流水'),
              button('钱包流水', () => walletHistory(user, 'futures', currency), 'btn small')
            )
          ),
          note('顾客 ' + r.owner + ' · 更新于 ' + clock(r.at, r.zone)),
          el(
            'p',
            {},
            '已结算盈亏 ',
            amount(t.settled),
            '　手续费 ' +
              t.commission +
              '　资金费收入 ' +
              t.fundingIn +
              '　支出 ' +
              t.fundingOut +
              '　保险基金到账 ' +
              t.insurance +
              ' ' +
              currency
          ),
          list
        )
      )
    } catch (e) {
      if (valid()) result.replaceChildren(el('p', { role: 'alert', class: 'bad' }, e.message))
    }
  }
  if (initial) read()
  return () => {
    live = false
    dlg?.close()
    result.replaceChildren()
  }
}
