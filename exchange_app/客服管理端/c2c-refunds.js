import {shortfallNote} from './c2c-shortfalls.js'
import { api, session } from './api.js'
import { note, el, beijingTime, button, dialog, feedback, yuan } from './ui.js'

const states = {
  reported: '等待买方核实到账',
  contested: '买方有异议',
  confirmed: '买方已确认到账',
  withdrawn: '卖方已撤回',
  dismissed: '管理员已驳回',
  applied: '已随案件结案',
}
const methods = { bank: '银行卡', alipay: '支付宝', wechat: '微信支付' }
const purposes = { full: '原收款全额', combined:'首次实收与补款合计原路退款', excess: '原付款中的多付差额', additional: '单独一笔重复付款' }
export function refundNote(row) {
  if (!row) return note('暂无双方登记的人民币退款')
  return el(
    'div',
    { class: 'stack' },
    el('strong', {}, '人民币退款 ¥' + yuan.format(row.amount) + ' · ' + states[row.state]),
    note(
      methods[row.channel] +
        ' · ' +
        purposes[row.purpose] +
        ' · 案件 #' +
        row.review +
        ' 第 ' +
        row.revision +
        ' 版',
    ),
    ...(row.shortfallSource?[note('原收款案件 #'+row.shortfallSource.review+' 第 '+row.shortfallSource.revision+' 版 · 首次 ¥'+row.shortfallSource.original+' + 补款 ¥'+row.shortfallSource.supplement)]:[]),
    note((row.purpose==='combined'?'两笔合计 ¥':'原收款 ¥') + yuan.format(row.paidAmount) + (row.paidReference ? ' · ' + row.paidReference : '')),
    note(
      '卖方退款汇出 ' +
        beijingTime(row.sentAt * 1000) +
        (row.sentReference ? ' · ' + row.sentReference : '') +
        (row.sellerEvidence ? ' · 图片 #' + row.sellerEvidence : ''),
    ),
    ...(row.receivedAt
      ? [
          note(
            '买方实收 ' +
              beijingTime(row.receivedAt * 1000) +
              (row.receivedReference ? ' · ' + row.receivedReference : '') +
              (row.buyerEvidence ? ' · 图片 #' + row.buyerEvidence : ''),
          ),
        ]
      : []),
    ...[row.contestReason, row.withdrawReason, row.dismissReason].filter(Boolean).map((s) => note(s)),
    ...(row.settlementEvent ? [note('托管 USDT 退回流水 #' + row.settlementEvent)] : []),
  )
}
export function refundPanel(d, { admin, act, refresh, current }) {
  const info = d.fiatRefund,
    root = el('section', { class: 'stack' }, el('h3', {}, '人民币原路退款'), refundNote(info.latest))
  if(info.excessDue)root.append(excessNote(info))
  if (admin && info.open && ['reported', 'contested'].includes(info.expected.state)) {
    root.append(
      button(
        '驳回本版退款凭证',
        () =>
          dialog(
            '核验并驳回第 ' + info.expected.revision + ' 版退款凭证',
            [{ key: 'reason', label: '双方可见的驳回依据', area: true }],
            '确认驳回',
            async (f) => {
              await act({
                kind: 'c2c_refund_dismiss',
                id: info.order,
                review: info.review,
                expected: info.expected,
                ...f,
              })
              await refresh()
            },
            refundNote(info.latest),
          ),
        'btn small danger',
      ),
    )
  }
  if (info.expected.revision > 1 && d.canInspect) {
    const history = el('div', { class: 'stack' }),
      control = button(
        '查看退款版本历史',
        async () => {
          control.disabled = true
          try {
            const page = await api(
              '/c2c/reviews/' + info.review + '/refunds?limit=10' + (before ? '&before=' + before : ''),
            )
            if (!current() || !root.isConnected || page.review !== info.review || page.order !== info.order) return
            history.append(...page.items.map(refundNote))
            before = page.next
            if (!before) control.remove()
            else control.textContent = '更早退款版本'
          } catch (e) {
            feedback(e.message, true)
          } finally {
            control.disabled = false
          }
        },
        'btn small',
      )
    let before = null
    root.append(control, history)
  }
  return root
}
function excessNote(info) {
  const bond=info.excessBond
  return note('单笔实收 ¥'+info.original.amount+'，订单 ¥'+info.orderFiat+'，'+(bond?.paid?'已用保证金结清差额 ¥':'应原路退回 ¥')+info.excessDue+'。'+
    (bond?' 折算单价 ¥'+bond.price+'，保证金方案 '+bond.quantity+' USDT'+(bond.paid?' 已入账。':bond.accepted?'，买方已确认。':bond.claim?'，等待买方确认。':'，须由买方确认。'):''))
}
// Capture the version displayed to the operator before opening a settlement form.
export function settlementNote(d) {
  const rows=[]
  if(d.fiatRefund)rows.push(refundNote(d.fiatRefund.latest))
  if(d.fiatRefund?.excessDue)rows.push(excessNote(d.fiatRefund))
  if(d.shortfall?.check)rows.push(shortfallNote(d.shortfall))
  return rows.length?el('div',{class:'stack'},...rows):undefined
}
export async function refundDialog(review, title, fields, confirm, submit) {
  const original = session()
  try {
    const d = await api('/c2c/reviews/' + encodeURIComponent(review))
    if (original !== session()) return
    if (d.review.seq !== String(review)) throw Error('复核案件已更新')
    const f = d.fiatRefund
    dialog(
      title,
      fields,
      confirm,
      (v) => submit({ ...v, refundCheck: f?.check ?? null, shortfallCheck: d.shortfall?.check ?? null }),
      settlementNote(d),
    )
  } catch (e) {
    feedback(e.message, true)
  }
}
