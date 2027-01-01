import { settlementDesk } from './settlement-desk.js'
import { el, button, beijingTime } from './ui.js'
import { walletHistory } from './ledger.js'
import { auditMarginLoans } from './margin-conditions.js'

const kind = (r) => (r.mode === 'repay' ? '一键还清' : '平仓为 ' + r.settle)
const money = (x, c) => x + ' ' + c
const small = (x) => el('small', {}, x)
const short = (x) => el('span', { title: x }, x.slice(0, 7) + '…' + x.slice(-4))
const dual = (value, extra) => el('div', {}, value, small(extra))
const time = (x) => beijingTime(x).replace(' 北京时间', '')
const fill = (r) =>
  !r.trade ? '原币还款' : (r.trade.side === 'buy' ? '买入 ' : '卖出 ') + money(r.trade.quantity, r.symbol)
const cols = [
  ['createdMs', '时间（北京）', (v) => time(v)],
  ['owner', '顾客 / 结算编号', (v, r) => dual(short(v), short(r.id))],
  ['symbol', '逐仓账户', (v, r) => dual(v + '/USDT', kind(r))],
  ['trade', '实际成交', (v, r) => (v ? dual(fill(r), money(v.cash, 'USDT')) : '无需成交')],
  ['legs', '归还本息', (legs, r) => dual(money(legs[0].paid, 'USDT'), money(legs[1].paid, r.symbol))],
  ['sweep', '结余去向', (v) => (v ? '已转现货' : '保留逐仓')]
]
const fact = (name, value) => [el('dt', {}, name), el('dd', {}, value)]
function detail(r) {
  const t = r.trade
  const d = el('dialog', { class: 'insurance-dialog exit-facts', 'aria-label': '逐仓结算回执' })
  d.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '逐仓结算回执'),
      button('关闭', () => d.close(), 'btn small')
    ),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      fact('顾客 UID', r.owner),
      fact('结算编号', r.id),
      fact('结算时间', beijingTime(r.createdMs)),
      fact('处理结果', r.symbol + '/USDT · ' + kind(r) + ' · 本息已结清'),
      fact('实际成交', fill(r)),
      t
        ? [
            fact('原委托编号', t.order),
            fact('保护价', money(t.price, 'USDT')),
            fact('成交额', money(t.cash, 'USDT') + ' · ' + t.fills + ' 笔'),
            fact('首末成交序号', '#' + t.first + ' 至 #' + t.last),
            fact('原币手续费', money(t.fee, t.feeAsset) + ' · 费率版本 ' + t.revision)
          ]
        : null
    ),
    ...r.legs.map((l) =>
      el(
        'section',
        { class: 'exit-leg' },
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, l.asset + ' 结算明细'),
          el(
            'div',
            { class: 'row' },
            button('逐仓流水', () => walletHistory(r.owner, 'margin:' + r.symbol, l.asset), 'btn small'),
            l.credit ? button('现货流水', () => walletHistory(r.owner, 'spot', l.asset), 'btn small') : null
          )
        ),
        el(
          'dl',
          { class: 'tron-receipt-facts' },
          fact('操作前可用', l.opening),
          fact('本金 / 利息', l.principal + ' / ' + l.interest),
          fact('已归还', money(l.paid, l.asset)),
          l.repayment ? fact('还款凭证', l.repayment) : null,
          fact('逐仓结余', l.remaining),
          l.credit ? fact('转回现货', l.transferred + ' · 流水 #' + l.debit + ' → #' + l.credit) : null
        )
      )
    )
  )
  d.addEventListener('close', () => d.remove(), { once: true })
  document.body.append(d)
  d.showModal()
  return d
}
export function marginExitDesk(host, owner) {
  return settlementDesk(host, owner, {
    title: '逐仓结算',
    market: '逐仓',
    hint: '按顾客、交易对或原始编号核对成交、还款和现货到账。',
    placeholder: '结算、还款或委托编号',
    action: button('借还对账', auditMarginLoans, 'btn small'),
    path: '/margin/exits',
    cols,
    detail,
    validate: (x, query) =>
      Array.isArray(x.legs) &&
      x.legs.length === 2 &&
      x.legs[0].asset === 'USDT' &&
      x.legs[1].asset === x.symbol &&
      (!query.symbol || query.symbol === x.symbol) &&
      (!query.uid || x.owner === query.uid) &&
      (!query.reference ||
        [x.id, x.trade?.order, ...x.legs.map((l) => l.repayment)].includes(query.reference))
  })
}
