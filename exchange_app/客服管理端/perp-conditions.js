import { api, act, session } from './api.js'
import { el, button, table, date, bookPricing, note } from './ui.js'

export const conditionStates = {
  armed: '等待触发',
  queued: '等待执行',
  triggered: '已提交子单',
  rejected: '触发后被拒',
  expired: '已到期',
  cancelled: '已撤销'
}
const source = (s) => (s === 'mark' ? '标记价' : '合约成交价')
export const conditionalColumns = [
  ['createdMs', '登记时间', (t) => date(t / 1000)],
  ['id', '条件单号'],
  ['owner', '账户'],
  ['symbol', '合约'],
  ['side', '方向', (s) => (s === 'buy' ? '开多' : '开空')],
  [
    'triggerPrice',
    '触发条件',
    (v, r) => source(r.workingType) + (r.direction === 'above' ? ' ≥ ' : ' ≤ ') + v
  ],
  ['quantity', '数量'],
  ['price', '子单价格', (v, r) => v || (r.priceMatch ? bookPricing(r.priceMatch) : '保护市价')],
  ['timeInForce', '有效方式'],
  ['protectionBps', '价差保护', (bps) => (bps == null ? '关闭' : bps / 100 + '%')],
  ['state', '条件状态', (s) => conditionStates[s]],
  [
    'observation',
    '实际触发',
    (o, r) => (o ? o[r.workingType].price + ' USDT · ' + date(o[o.source].atMs / 1000) : '—')
  ],
  ['child', '子单 / 已成交', (c) => (c ? c.id + ' / ' + c.filled : '—')],
  ['reason', '原因']
]
export async function auditConditions() {
  const owner = session()
  try {
    const r = await api('/perp/conditions/audit')
    if (session() === owner)
      alert(
        '条件单 ' +
          r.plans +
          ' 笔，触发行情 ' +
          r.events +
          ' 次，子单 ' +
          r.children +
          ' 笔，差异 ' +
          r.mismatches +
          ' 项。'
      )
  } catch (e) {
    if (session() === owner) alert(e.message)
  }
}
export function conditionalRules() {
  const owner = session(),
    modal = el('dialog', { 'aria-label': '合约价差保护规则', class: 'c2c-receipt-dialog' }),
    body = el('div', { class: 'stack' })
  modal.append(
    el('h2', {}, '合约价差保护规则'),
    note('新版本适用于之后确认的条件单，已登记的条件单沿用原阈值。'),
    body,
    button('关闭', () => modal.close())
  )
  document.body.append(modal)
  modal.onclose = () => modal.remove()
  modal.showModal()
  const current = () => modal.open && session() === owner
  let sending = false
  async function read() {
    try {
      const r = await api('/perp/conditions/rules')
      if (!current()) return
      body.replaceChildren(
        table(
          r.items,
          [
            ['symbol', '合约'],
            ['bps', '当前上限', (v) => v / 100 + '%'],
            ['revision', '版本']
          ],
          (row) =>
            button(
              '调整阈值',
              () => {
                const field = el('input', {
                  type: 'number',
                  min: '0.01',
                  max: '100',
                  step: '0.01',
                  'aria-label': '偏离上限百分比',
                  value: String(row.bps / 100)
                })
                const message = el('p', { role: 'alert' })
                const save = button('发布新版本', async () => {
                  if (sending || !current()) return
                  const raw = field.value
                  if (!/^\d{1,3}(?:\.\d{1,2})?$/.test(raw) || Number(raw) <= 0 || Number(raw) > 100) {
                    message.textContent = '请输入 0.01 至 100 之间的百分比'
                    return
                  }
                  sending = true
                  save.disabled = true
                  try {
                    const r = await act({
                      kind: 'perp_trigger_rule',
                      symbol: row.symbol,
                      expected: row.revision,
                      bps: Math.round(Number(raw) * 100)
                    })
                    if (!current()) return
                    if (r.triggerRule?.symbol !== row.symbol) throw Error('规则回报不一致')
                    await read()
                  } catch (e) {
                    if (current()) message.textContent = e.message
                  } finally {
                    sending = false
                    save.disabled = false
                  }
                })
                body.replaceChildren(
                  el('label', {}, row.symbol + ' 偏离上限（%）', field),
                  message,
                  save,
                  button('返回规则列表', read, 'btn small')
                )
              },
              'btn small'
            )
        )
      )
    } catch (e) {
      if (current()) body.replaceChildren(note(e.message), button('刷新规则', read))
    }
  }
  read()
}
