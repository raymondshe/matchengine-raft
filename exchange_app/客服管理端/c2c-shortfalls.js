import { api } from './api.js'
import { note, el, beijingTime, button, dialog, feedback } from './ui.js'

const names = {
  reported: '等待买方核对差额',
  accepted: '等待买方补付',
  sent: '等待卖方核收',
  confirmed: '卖方已确认足额',
  contested: '双方有异议',
  withdrawn: '卖方已撤回',
  dismissed: '管理员已驳回',
}
function eventNote(row) {
  return el(
    'div',
    { class: 'stack' },
    el('strong', {}, names[row.state] + ' · 第 ' + row.revision + ' 版'),
    ...(row.amount
      ? [
          note(
            '¥' +
              row.amount +
              ' · ' +
              row.reference +
              ' · ' +
              beijingTime(row.happened * 1000) +
              (row.evidence ? ' · 凭证 #' + row.evidence : ''),
          ),
        ]
      : []),
    ...(row.reason ? [note(row.reason)] : []),
  )
}
export function shortfallNote(info) {
  if (!info?.original) return note('暂无少付款登记')
  return el(
    'div',
    { class: 'stack' },
    el(
      'strong',
      {},
      names[info.check.state] + ' · 案件 #' + info.review + ' 第 ' + info.check.revision + ' 版',
    ),
    note('订单应收 ¥' + info.fiat + ' · 首次实收 ¥' + info.original.amount + ' · 差额 ¥' + info.outstanding),
    note('首次收款流水 ' + info.original.reference),
    ...(info.original.correctsFull ? [note('卖方已更正先前同一笔流水的足额声明。')] : []),
    ...(info.sent ? [note('买方登记补付 ¥' + info.sent.amount + ' · ' + info.sent.reference)] : []),
    ...(info.confirmed
      ? [note('卖方核实补收 ¥' + info.confirmed.amount + ' · ' + info.confirmed.reference)]
      : []),
    ...(info.latest?.reason ? [note(info.latest.reason)] : []),
  )
}
export function shortfallPanel(d, { admin, act, refresh, current }) {
  const info = d.shortfall,
    root = el('section', { class: 'stack' }, el('h3', {}, '人民币少付款核对'), shortfallNote(info))
  if (!info.check) return root
  if (admin && info.open && ['reported', 'accepted', 'sent', 'contested'].includes(info.check.state)) {
    root.append(
      button(
        '驳回本轮补款申请',
        () =>
          dialog(
            '核验第 ' + info.check.revision + ' 版少付款记录',
            [{ key: 'reason', label: '双方可见的核验依据', area: true }],
            '确认驳回',
            async ({ reason }) => {
              if (!current()) throw Error('请重新打开当前案件')
              await act({
                kind: 'c2c_short_dismiss',
                id: info.order,
                review: info.review,
                revision: info.check.revision,
                reason,
              })
              await refresh()
            },
            shortfallNote(info),
          ),
        'btn small danger',
      ),
    )
  }
  const history = el('div', { class: 'stack' })
  let before = null
  const more = button(
    '查看逐笔核对记录',
    async () => {
      more.disabled = true
      try {
        const page = await api(
          '/c2c/reviews/' + info.review + '/shortfall/history' + (before ? '?before=' + before : ''),
        )
        if (!current() || !root.isConnected || page.review !== info.review || page.order !== info.order)
          return
        history.append(...page.items.map(eventNote))
        before = page.next
        if (before) more.textContent = '更早记录'
        else more.remove()
      } catch (e) {
        feedback(e.message, true)
      } finally {
        more.disabled = false
      }
    },
    'btn small',
  )
  root.append(more, history)
  return root
}
