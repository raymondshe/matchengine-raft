import { api, session } from './api.js'
import { el, button, note, table, beijingTime, detailPanel } from './ui.js'
import { ledgerAudit } from './ledger.js'
import { showLeverage } from './position-leverage.js'
import { batchVerifier, leverageMarkets, leverageSides } from '../shared/security/leverage-batch.js'

const short = (x) => el('span', { title: x }, x.slice(0, 6) + '…' + x.slice(-6))
const pair = (a, b) => (a || '—') + ' → ' + (b || '—')
const deskTime = (t) => beijingTime(t).replace(' 北京时间', '')
export function leverageBatchDesk(host, owner) {
  const current = session(),
    check = batchVerifier()
  let active = true,
    revision = 0,
    filters = {},
    modal
  const valid = () => active && current === session()
  const field = (placeholder) => el('input', { 'aria-label': placeholder, placeholder, maxlength: 64 })
  const uid = field('顾客 UID'),
    reference = field('批次号、仓位号或单笔回执号')
  const symbol = el(
    'select',
    { 'aria-label': '交易对' },
    el('option', { value: '' }, '全部合约'),
    leverageMarkets.map((x) => el('option', { value: x }, x + '/USDT'))
  )
  const form = el(
    'form',
    {
      class: 'toolbar transfer-query lv-search',
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    uid,
    reference,
    symbol,
    el('button', { type: 'submit', class: 'btn primary small' }, '查询'),
    button(
      '重置',
      () => {
        form.reset()
        search()
      },
      'btn small'
    )
  )
  const body = el('section', { class: 'panel lv-records', 'aria-live': 'polite' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '批量调杠杆'),
        button('核对持仓杠杆和总账', ledgerAudit, 'btn small')
      ),
      note(
        '按仓位号查询时，只列出实际调整过该仓位的批次。也可按批次号或单笔回执号核对。金额与价格均为 USDT。'
      ),
      form
    ),
    body
  )
  function search() {
    filters = {}
    if (uid.value.trim()) filters.uid = uid.value.trim()
    if (reference.value.trim()) filters.reference = reference.value.trim()
    if (symbol.value) filters.symbol = symbol.value
    load([])
  }
  function detail(r) {
    if (!valid()) return
    const panel = detailPanel('批量调杠杆回执')
    modal = panel.modal
    modal.classList.add('lv-detail')
    panel.body.replaceChildren(
      el(
        'strong',
        {},
        r.request.symbol +
          '/USDT · ' +
          (r.request.contracts.length ? '指定仓位' : leverageSides[r.request.side]) +
          ' · 调整至 ' +
          r.request.target +
          '× · ' +
          r.lines.length +
          ' 笔'
      ),
      el(
        'div',
        {},
        note('顾客 UID ' + r.owner),
        note('批次 ' + r.id + ' · ' + beijingTime(r.createdMs)),
        note('标记价 ' + r.mark + ' · ' + beijingTime(r.markAt))
      ),
      el(
        'div',
        { class: 'panel-head' },
        el('strong', {}, '合约可用 ' + pair(r.freeBefore, r.freeAfter)),
        note('追加 ' + r.add + ' · 取回 ' + r.remove)
      ),
      table(
        r.lines,
        [
          ['contract', '仓位', short],
          ['side', '方向 / 数量', (s, x) => leverageSides[s] + ' ' + x.quantity],
          ['target', '杠杆', (v, x) => pair(x.previous + '×', v + '×')],
          ['marginAfter', '保证金', (v, x) => pair(x.marginBefore, v)],
          ['triggerAfter', '强平触发价', (v, x) => pair(x.triggerBefore, v)],
          ['movement', '流水', (v) => (v ? '#' + v : '余额未变')]
        ],
        (x) => button('单笔回执', () => showLeverage(x), 'btn small')
      ),
      ...r.skipped.map((x) =>
        note(leverageSides[x.side] + ' ' + x.contract + ' · 已是 ' + x.previous + '×，保持不变')
      )
    )
  }
  async function load(trail) {
    const mine = ++revision,
      f = { scope: 'platform', limit: 12, ...filters }
    if (trail.length) f.before = trail.at(-1)
    body.replaceChildren(note('正在核对批次与保证金…'))
    try {
      const page = await api('/positions/leverage/batches?' + new URLSearchParams(f))
      if (!valid() || revision !== mine) return
      if (
        page.owner !== owner ||
        page.scope !== 'platform' ||
        !Array.isArray(page.items) ||
        page.items.length > 12 ||
        !page.items.every(
          (r) =>
            check.receipt(r, r.owner) &&
            (!f.uid || f.uid === r.owner) &&
            (!f.symbol || f.symbol === r.request.symbol) &&
            (!f.reference ||
              r.id === f.reference ||
              r.lines.some((x) => [x.id, x.contract].includes(f.reference)))
        ) ||
        !(page.next === null || page.next === page.items.at(-1)?.seq)
      )
        throw Error('批次金额或调整范围核对失败')
      body.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('h2', {}, '调整记录'),
          el(
            'div',
            { class: 'row' },
            trail.length ? button('上一页', () => load(trail.slice(0, -1)), 'btn small') : null,
            note('第 ' + (trail.length + 1) + ' 页'),
            page.next ? button('下一页', () => load([...trail, page.next]), 'btn small') : null
          )
        ),
        page.items.length
          ? table(
              page.items,
              [
                ['createdMs', '北京时间', deskTime],
                ['owner', '顾客 UID', short],
                ['id', '批次', short],
                [
                  'request',
                  '合约 / 目标',
                  (s) =>
                    s.symbol +
                    ' · ' +
                    (s.contracts.length ? '指定仓位' : leverageSides[s.side]) +
                    ' ' +
                    s.target +
                    '×'
                ],
                ['lines', '已调笔数', (v) => v.length],
                ['add', '追加'],
                ['remove', '取回'],
                ['freeAfter', '合约可用', (v, x) => pair(x.freeBefore, v)]
              ],
              (r) => button('核对批次', () => detail(r), 'btn small lv-inspect')
            )
          : note('没有匹配的调整批次')
      )
    } catch (e) {
      if (valid() && revision === mine)
        body.replaceChildren(
          note(e.message),
          button('重试', () => load(trail))
        )
    }
  }
  load([])
  return () => {
    active = false
    modal?.close()
  }
}
