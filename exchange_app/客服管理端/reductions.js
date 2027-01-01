import { settlementDesk } from './settlement-desk.js'
import { el, button, beijingTime } from './ui.js'
import { auditCloses } from './perp-closes.js'
import { walletHistory } from './ledger.js'

const short = (x) => el('span', { title: x }, x.slice(0, 7) + '…' + x.slice(-5))
const pair = (a, b) => el('div', {}, a, el('small', {}, b))
const direction = (r) => (r.direction === 'long' ? '减多仓' : '减空仓')
const mode = (r) =>
  ({ oldest: '先开先平', newest: '后开先平', proportional: '等比例' })[r.terms.request.allocation]
const cols = [
  ['createdMs', '时间（北京）', (v) => beijingTime(v).replace(' 北京时间', '')],
  ['owner', '顾客 / 减仓编号', (v, r) => pair(short(v), short(r.id))],
  ['symbol', '合约', (v, r) => pair(v + '/USDT', direction(r))],
  ['quantity', '减仓数量', (v, r) => v + ' ' + r.symbol],
  ['orders', '仓位 / 成交', (v, r) => pair(v.length + ' 笔', r.terms.total.count + ' 笔')],
  ['terms', '均价 / 实现盈亏', (t) => pair(t.total.average, t.total.pnl + ' USDT')],
  ['terms', '保证金释放 / 可用变化', (t) => pair(t.total.margin, t.net + ' USDT')]
]
const fact = (k, v) => [el('dt', {}, k), el('dd', {}, v)]
function detail(r) {
  const t = r.terms
  const d = el('dialog', { class: 'insurance-dialog exit-facts', 'aria-label': '同向减仓回执' })
  d.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '同向减仓回执'),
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
      fact('减仓编号', r.id),
      fact('成交时间', beijingTime(r.createdMs)),
      fact('持仓量', t.size + ' → ' + t.remaining + ' ' + r.symbol),
      fact('操作', direction(r) + ' · ' + mode(r) + ' · ' + r.quantity + ' ' + r.symbol),
      fact('试算标记价', t.mark + ' USDT · ' + beijingTime(t.observedMs)),
      fact('保护区间', t.low + ' – ' + t.high + ' USDT'),
      fact('费率版本', t.feeRevision),
      fact('可用 USDT', t.freeBefore + ' → ' + t.freeAfter),
      fact('冻结 USDT', t.heldBefore + ' → ' + t.heldAfter),
      fact('本组均价', t.total.average + ' USDT · ' + t.total.count + ' 笔成交'),
      fact('保证金释放 / 实现盈亏', t.total.margin + ' / ' + t.total.pnl + ' USDT'),
      fact('合计手续费', t.total.fee + ' USDT · ' + t.total.bnbFee + ' BNB'),
      fact('合约账本序号', '#' + r.before + ' → #' + r.after)
    ),
    ...t.lines.map((line, i) => {
      const l = line.close
      return el(
        'section',
        { class: 'exit-leg' },
        el('strong', {}, '仓位 ' + (i + 1) + ' · ' + line.size + ' → ' + line.remaining + ' ' + r.symbol),
        el(
          'dl',
          { class: 'tron-receipt-facts' },
          fact('原仓编号', line.contract),
          fact('委托编号', r.orders[i]),
          fact('开仓时间', beijingTime(line.opened * 1000)),
          fact('开仓均价 / 杠杆', line.entry + ' USDT · ' + (line.leverage ? line.leverage + '×' : '—')),
          fact('可平 / 已平', line.available + ' / ' + line.quantity + ' ' + r.symbol),
          fact('平仓均价 / 成交额', l.average + ' / ' + l.quote + ' USDT · ' + l.count + ' 笔'),
          fact('释放保证金', l.margin + ' USDT'),
          fact('平仓盈亏', l.pnl + ' USDT'),
          fact('实付手续费', l.fee + ' USDT · ' + l.bnbFee + ' BNB'),
          fact('XLAN 变动', l.xlanDelta + ' XLAN · 返还 ' + l.xlanRefund + ' USDT'),
          fact('VIP 返费', l.vipUsdt + ' USDT · ' + l.vipBnb + ' BNB')
        )
      )
    })
  )
  d.addEventListener('close', () => d.remove(), { once: true })
  document.body.append(d)
  d.showModal()
  return d
}
export function reductionDesk(host, owner) {
  return settlementDesk(host, owner, {
    title: '同向减仓',
    market: '合约',
    hint: '按顾客、仓位、子委托或减仓编号核对各笔成交与保证金。',
    placeholder: '减仓、仓位或委托编号',
    action: button('平仓对账', auditCloses, 'btn small'),
    path: '/positions/reduce',
    cols,
    detail,
    validate: (x, q) =>
      x?.id &&
      x?.owner &&
      x.owner === x.terms?.owner &&
      x.id === x.terms.id &&
      x.quantity === x.terms.quantity &&
      x.symbol === x.terms.request.symbol &&
      x.direction === x.terms.request.direction &&
      !!mode(x) &&
      Array.isArray(x.orders) &&
      x.orders.length > 0 &&
      x.orders.length === x.terms.lines.length &&
      new Set(x.orders).size === x.orders.length &&
      (!q.symbol || q.symbol === x.symbol) &&
      (!q.uid || q.uid === x.owner) &&
      (!q.reference || [x.id, ...x.orders, ...x.terms.lines.map((l) => l.contract)].includes(q.reference))
  })
}
