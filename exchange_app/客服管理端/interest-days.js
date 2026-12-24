import { api, session } from './api.js'
import { el, note, table, button, detailPanel } from './ui.js'
import {
  dailyNote,
  periods,
  zoneNames,
  elapsedLabel,
  timeLabel,
  localDay,
  dayQuery,
  interestDays
} from '../shared/security/interest-days.js'

export function dailyInterest({ uid, symbol, asset }, showReceipt, sources) {
  const { modal, body } = detailPanel('逐仓利息日账单')
  modal.classList.add('interest-sheet', 'interest-days')
  const who = session(),
    model = interestDays()
  let serial = 0,
    report = null,
    filter,
    items = []
  const pick = (label, entries) =>
    el(
      'select',
      { 'aria-label': label },
      entries.map(([value, name]) => el('option', { value }, name))
    )
  const days = pick(
    '周期',
    periods.map((n) => [n, n + ' 天'])
  )
  const zone = pick('时区', Object.entries(zoneNames))
  const coin = pick(
    '计息币种',
    ['USDT', symbol].map((k) => [k, k])
  )
  coin.value = asset
  const end = el('input', { type: 'date', 'aria-label': '截止日', min: '2009-01-03' })
  const status = el('div', { role: 'status', class: 'muted' }),
    summary = el('div', { class: 'calendar-summary' }),
    proof = el('div', { class: 'calendar-proof' })
  const controls = el(
    'div',
    { class: 'toolbar' },
    coin,
    zone,
    days,
    el('label', {}, ' 截至 ', end),
    button('刷新日账单', () => load(), 'btn small'),
    button(
      '回到今天',
      () => {
        end.value = ''
        load()
      },
      'btn small'
    )
  )
  body.replaceChildren(
    el('strong', {}, symbol + '/USDT 逐仓 · 账户 ' + uid),
    controls,
    status,
    summary,
    proof
  )
  const valid = (n) => serial === n && who === session() && modal.open
  function stamp(t) {
    return timeLabel(t, filter.zone)
  }
  async function load() {
    const n = ++serial
    end.max = localDay(Date.now() / 1000, zone.value)
    filter = {
      symbol,
      asset: coin.value,
      owner: uid,
      days: Number(days.value),
      zone: zone.value,
      end: end.value
    }
    report = null
    proof.replaceChildren()
    summary.replaceChildren()
    status.textContent = '正在核对日账单…'
    try {
      const r = await api(dayQuery(filter, null, null, null, true))
      if (!valid(n)) return
      if (!model.valid(r, filter)) throw Error('账期、账户或利息合计不符，请刷新核对')
      report = r
      status.textContent =
        r.scope.start +
        ' 至 ' +
        r.scope.end +
        ' · ' +
        zoneNames[filter.zone] +
        ' · 核对时间 ' +
        stamp(r.scope.asOf) +
        ' · 年化 ' +
        r.annualPercent +
        '%'
      const t = r.totals
      if (r.since) summary.append(note('逐日记录从 ' + stamp(r.since) + ' 开始。更早记录可查借还流水。'))
      if (!r.rows.length) {
        summary.append(note('没有可核对的计息时段'))
        return
      }
      summary.append(
        el(
          'strong',
          {},
          '本期产生 ' +
            t.accrued +
            ' ' +
            filter.asset +
            '　入账 ' +
            t.booked +
            '　实付 ' +
            t.paid +
            '　期末应付 ' +
            r.rows[0].close.due
        ),
        note(dailyNote),
        table(
          r.rows,
          [
            ['date', '日期'],
            ['seconds', '计息时长', elapsedLabel],
            ['open', '期初本金', (v) => v.principal],
            ['close', '期末本金', (v) => v.principal],
            ['open', '期初欠息', (v) => v.due],
            ['accrued', '本日产生'],
            ['booked', '借还入账'],
            ['paid', '实付利息'],
            ['close', '期末应付', (v) => v.due],
            ['close', '其中未入账', (v) => v.pending],
            ['count', '笔数']
          ],
          (d) => button('核对当日', () => showDay(d.date), 'btn small')
        )
      )
    } catch (e) {
      if (valid(n)) status.textContent = e.message
    }
  }
  async function showDay(day, after) {
    const n = ++serial
    if (!after) items = []
    proof.replaceChildren(note('正在核对计息明细…'))
    try {
      const r = await api(dayQuery(filter, report, day, after, true))
      if (!valid(n)) return
      if (!model.detail(r, report, day, items)) throw Error('当日明细与汇总不符，请刷新日账单')
      items = items.concat(r.items)
      const d = r.rows[0]
      proof.replaceChildren(
        el('h3', {}, day + ' · ' + filter.asset + ' · 当日计息核对'),
        note(
          stamp(d.from) +
            ' 至 ' +
            stamp(d.until) +
            '　借入本金 ' +
            d.borrowed +
            '　归还本金 ' +
            d.repaid +
            '　产生利息 ' +
            d.accrued +
            '　实付 ' +
            d.paid
        )
      )
      if (items.length)
        proof.append(
          table(
            items,
            [
              ['at', '计息截止', stamp],
              ['source', '借还来源', (v) => sources[v] || v],
              ['principal', '此前本金'],
              ['from', '本段时长', (v, r) => elapsedLabel(r.at - v)],
              ['accrued', '本段产生'],
              ['booked', '入账利息'],
              ['paid', '实付利息'],
              ['change', '本金变动'],
              ['balance', '剩余本金', (b) => b.principal],
              ['balance', '剩余欠息', (b) => b.due]
            ],
            (r) =>
              button(
                '原始凭证',
                () => showReceipt({ uid, symbol, asset: filter.asset, reference: r.id }),
                'btn small'
              )
          )
        )
      if (r.next) proof.append(button('继续加载', () => showDay(day, r.next), 'btn small'))
      else
        proof.append(
          note(
            '最后时段 ' +
              stamp(d.tail.from) +
              ' 至 ' +
              stamp(d.until) +
              '，本金 ' +
              d.close.principal +
              '，产生 ' +
              d.tail.accrued +
              ' ' +
              filter.asset +
              '。'
          )
        )
      proof.scrollIntoView({ block: 'nearest' })
    } catch (e) {
      if (valid(n)) proof.replaceChildren(note(e.message))
    }
  }
  controls.onchange = () => load()
  load()
}
