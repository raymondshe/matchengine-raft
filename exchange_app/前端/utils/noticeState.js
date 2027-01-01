import Decimal from 'decimal.js'
export const noticeSeq = (n) =>
  typeof n === 'string' && /^(0|[1-9]\d{0,18})$/.test(n) && (n.length < 19 || n <= '9223372036854775807')
export function validNoticeSummary(s, revision) {
  if (
    !['funds', 'trades'].every(
      (lane) =>
        noticeSeq(s?.[lane]?.revision) &&
        typeof s[lane].unread === 'boolean' &&
        typeof s[lane].muted === 'boolean'
    )
  )
    return false
  return (
    revision === undefined ||
    (noticeSeq(revision) && new Decimal(s.funds.revision).plus(s.trades.revision).toFixed() === revision)
  )
}
export const showUnread = (s) => !!s?.unread && !s.muted
export function notificationEntry(user) {
  const state = user?.accountStream?.notices
  if (user?.positionGuardUnread) return { section: 'guard', label: '有未读合约保护通知', dot: true }
  if (user?.marginCallUnread) return { section: 'margin', label: '有未读逐仓风险通知', dot: true }
  if (user?.alertUnread) return { section: 'events', label: '有未读行情提醒', dot: true }
  if (showUnread(state?.funds)) return { section: 'funds', label: '有未读资金通知', dot: true }
  if (showUnread(state?.trades)) return { section: 'trades', label: '有未读成交通知', dot: true }
  return { section: 'events', label: '通知中心', dot: false }
}
