import { api, session } from './api.js'
import { el, button, table, note, date } from './ui.js'
const names = {
  EXPIRE_MAKER: '原挂单到期',
  EXPIRE_TAKER: '新单到期',
  EXPIRE_BOTH: '双方到期',
  DECREMENT: '双方等量减单'
}
const roles = { taker: '新单', maker: '原挂单' }
export const preventionColumns = [
  ['createdMs', '发生时间', (v) => date(v / 1000)],
  ['owner', '账户'],
  ['venue', '市场', (v) => (v === 'perp' ? '永续合约' : '现货或逐仓')],
  ['symbol', '交易对'],
  ['mode', '保护方式', (v) => names[v]],
  ['price', '相遇价'],
  ['overlap', '相遇量']
]
export function showPrevention(e) {
  const dialog = el('dialog', { class: 'order-cancel-detail', 'aria-label': '自成交保护回执' }),
    check = el('p', {}),
    owner = session()
  const legs = Object.entries(roles).map(([key, label]) => ({
    ...e[key],
    label,
    direction: e[key].side === 'buy' ? '买入' : '卖出'
  }))
  dialog.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '自成交保护回执'),
      button('关闭', () => dialog.close(), 'btn small')
    ),
    note(e.symbol + '/USDT · ' + names[e.mode] + ' · 相遇价 ' + e.price + ' USDT'),
    table(legs, [
      ['label', '角色'],
      ['direction', '方向'],
      ['wallet', '账户', v => v === 'futures' ? '合约账户' : v === 'spot' ? '现货账户' : '逐仓 ' + v.slice(7)],
      ['before', '相遇前余量'],
      ['prevented', '保护到期'],
      ['after', '处理后余量'],
      ['released', '解冻'],
      ['repaid', '已还款'],
      ['asset', '资产']
    ]),
    ...legs.map((o) =>
      el(
        'p',
        { class: 'muted' },
        o.label + ' ' + o.id + (o.loanReceipt ? ' · 还款流水 ' + o.loanReceipt : '')
      )
    ),
    ...(e.oco ? [note('同组条件 ' + e.oco.id + ' · 另外解冻 ' + e.oco.released + ' ' + e.maker.asset +
      (e.oco.repaid==null?'':' · 实还 '+e.oco.repaid+' '+e.maker.asset) + (e.oco.loanReceipt?' · 还款流水 '+e.oco.loanReceipt:''))] : []),
    button(
      '核对保护账本',
      async () => {
        try {
          const result = await api('/orders/prevented-matches/' + encodeURIComponent(e.id) + '/audit')
          if (dialog.open && session() === owner && result.id === e.id)
            check.textContent = result.mismatches + ' 项差异'
        } catch (error) {
          if (dialog.open && session() === owner) check.textContent = error.message
        }
      },
      'btn small'
    ),
    check
  )
  document.body.append(dialog)
  dialog.addEventListener('close', () => dialog.remove(), { once: true })
  dialog.showModal()
}
