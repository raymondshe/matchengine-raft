import { settlementDesk } from './settlement-desk.js'
import { el, button, table, beijingTime } from './ui.js'
import { auditCloses } from './perp-closes.js'
import { walletHistory } from './ledger.js'

const short = (x) => el('span', { title: x }, x.slice(0, 7) + '…' + x.slice(-5))
const pair = (a, b) => el('div', {}, a, el('small', {}, b))
const direction = (r) =>
  (r.direction === 'long' ? '空转多' : '多转空') + ' · ' + r.terms.request.leverage + '×'
const cols = [
  ['createdMs', '时间（北京）', (v) => beijingTime(v).replace(' 北京时间', '')],
  ['owner', '顾客 / 反手编号', (v, r) => pair(short(v), short(r.id))],
  ['symbol', '合约', (v, r) => pair(v + '/USDT', direction(r))],
  ['quantity', '每笔数量', (v, r) => v + ' ' + r.symbol],
  ['closeOrder', '平仓 / 开仓均价', (v, r) => pair(r.terms.close.average, r.terms.open.average)],
  ['terms', '盈亏 / 新保证金', (t) => pair(t.close.pnl + ' USDT', t.open.margin + ' USDT')]
]
const fact = (k, v) => [el('dt', {}, k), el('dd', {}, v)]
function detail(r) {
  const t = r.terms
  const d = el('dialog', { class: 'insurance-dialog exit-facts', 'aria-label': '合约反手回执' })
  d.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '合约反手回执'),
      el(
        'div',
        { class: 'row' },
        button('合约流水', () => walletHistory(r.owner, 'futures', 'USDT'), 'btn small'),
        button('关闭', () => d.close(), 'btn small')
      )
    ),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      fact('顾客 UID', r.owner),
      fact('反手编号', r.id),
      fact('成交时间', beijingTime(r.createdMs)),
      fact('原仓位', r.contract),
      fact('操作', direction(r) + ' · ' + r.quantity + ' ' + r.symbol),
      fact('试算标记价', t.mark + ' USDT · ' + beijingTime(t.observedMs)),
      fact('保护区间', t.low + ' – ' + t.high + ' USDT'),
      fact('费率版本', t.feeRevision),
      fact('可用 USDT', t.freeBefore + ' → ' + t.freeAfter),
      fact('冻结 USDT', t.heldBefore + ' → ' + t.heldAfter),
      fact('新仓首个强平触发价', t.nearestTrigger || '有效价格内无触发点'),
      fact('合约账本序号', '#' + r.before + ' → #' + r.between + ' → #' + r.after)
    ),
    ...['close', 'open'].map((k) => {
      const l = t[k]
      return el(
        'section',
        { class: 'exit-leg' },
        el('strong', {}, k === 'close' ? '平仓成交' : '反向开仓'),
        el(
          'dl',
          { class: 'tron-receipt-facts' },
          fact('委托编号', r[k + 'Order']),
          fact('成交', l.count + ' 笔 · #' + r[k + 'First'] + ' 至 #' + r[k + 'Last']),
          fact('均价 / 成交额', l.average + ' / ' + l.quote + ' USDT'),
          fact(k === 'close' ? '释放保证金' : '占用保证金', l.margin + ' USDT'),
          k === 'close' ? fact('平仓盈亏', l.pnl + ' USDT') : null,
          fact('实付手续费', l.fee + ' USDT · ' + l.bnbFee + ' BNB'),
          fact('XLAN 变动', l.xlanDelta + ' XLAN · 返还 ' + l.xlanRefund + ' USDT'),
          fact('VIP 返费', l.vipUsdt + ' USDT · ' + l.vipBnb + ' BNB')
        )
      )
    }),
    el('h3', {}, '反向新仓'),
    table(r.lots, [
      ['id', '仓位编号'],
      ['fill', '成交编号'],
      ['entry', '开仓价'],
      ['quantity', '数量'],
      ['margin', '保证金'],
      ['ownTrigger', '强平触发价', (v) => v || '—']
    ])
  )
  d.addEventListener('close', () => d.remove(), { once: true })
  document.body.append(d)
  d.showModal()
  return d
}
export function reversalDesk(host, owner) {
  return settlementDesk(host, owner, {
    title: '合约反手',
    market: '合约',
    hint: '按原仓、新仓、反手编号或任一委托核对两笔成交、盈亏和合约保证金。',
    placeholder: '反手、仓位或委托编号',
    action: button('平仓对账', auditCloses, 'btn small'),
    path: '/positions/reversals',
    cols,
    detail,
    validate: (x, q) =>
      x?.id &&
      x?.owner &&
      x.owner === x.terms?.owner &&
      x.id === x.terms.id &&
      x.quantity === x.terms.quantity &&
      x.symbol === x.terms.symbol &&
      x.openOrder !== x.closeOrder &&
      Array.isArray(x.lots) &&
      x.lots.length === x.terms.open.count &&
      (!q.symbol || q.symbol === x.symbol) &&
      (!q.uid || q.uid === x.owner) &&
      (!q.reference ||
        [x.id, x.contract, x.closeOrder, x.openOrder, ...x.lots.map((l) => l.id)].includes(q.reference))
  })
}
