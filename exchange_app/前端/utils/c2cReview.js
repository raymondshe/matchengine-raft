export const reviewIssues = {
  account_review: '账户安全复核',
  order_dispute: '订单申诉',
  release_delay: '已付款，卖方尚未放币',
  payment_missing: '买方已标记付款，卖方尚未到账',
  payment_details: '订单收款信息需要核对',
  amount_difference: '实际转账金额与订单不符',
  legacy: '原订单申诉',
  paid_after_cancel: '订单已取消或超时，买方已付款',
  not_received: '已放币，卖方未收到款',
  underpaid: '实际到账金额不足',
  overpaid: '买方支付金额过多',
  chargeback: '放币后出现退单',
  other: '其他交易问题'
}
export const reviewResults = {
  fast_release: '广告方已快速收币', fast_cancel: '广告方已快速取消',
  resolve_release: '托管款已放给买方',
  resolve_refund: '托管款已退回卖方或广告',
  bond_paid: 'USDT 保证金赔付已到账',
  agreement: '双方已确认和解',
  staff_closed: '客服已结案',
  appeal_withdrawn: '发起人已撤回申诉'
}
export const handoffNames = {
  timeout: '交易对方超时未回复',
  failed: '双方未能协商一致',
  party: '当事人请求客服介入',
  agent: '工作人员已接待',
  restriction: '账户安全复核'
}
export function noticeStatus(n) {
  if (n.state === 'sent') return n.transport === 'local-mailbox' ? '已投递至开发信箱' : '邮件服务已接收'
  if (n.state === 'queued') return n.attempts ? '等待重试' : '等待投递'
  return { obsolete: '进度已更新', sending: '投递中', unbound: '账户尚未绑定邮箱' }[n.state]
}
export function escrowIssues(state, buyer) {
  if (state === 'pending') return ['payment_details', 'order_dispute']
  if (state === 'paid')
    return [buyer ? 'release_delay' : 'payment_missing', 'amount_difference', 'order_dispute']
  return []
}
export function remainingReply(due, now) {
  const seconds = Math.max(0, Math.ceil((due - now) / 1000))
  return Math.floor(seconds / 60) + ' 分 ' + String(seconds % 60).padStart(2, '0') + ' 秒'
}
export function appealBody(r, action, uid) {
  if (
    !uid ||
    !r?.order ||
    !/^[1-9]\d*$/.test(r.seq || '') ||
    r.phase !== 'escrow' ||
    r.state !== 'open' ||
    r.orderState !== 'disputed' ||
    !r.appeal ||
    r.restricted
  )
    throw Error('请刷新当前托管申诉')
  const common = { id: r.order, review: r.seq }
  if (
    action === 'withdraw' &&
    r.openedBy === uid &&
    ['pending', 'paid'].includes(r.originState) &&
    r.appeal.response !== 'failed' &&
    r.claim?.state !== 'pending'
  )
    return { kind: 'c2c_appeal_withdraw', ...common, restore: r.originState }
  if (action === 'escalate' && ['reply', 'agreement'].includes(r.appeal.stage))
    return { kind: 'c2c_appeal_escalate', ...common }
  if (['agreed', 'failed'].includes(action) && r.openedBy !== uid && r.appeal.stage === 'reply')
    return { kind: 'c2c_appeal_reply', ...common, response: action }
  throw Error('当前账户或协商进度已经变化')
}
export function afterSaleIssues(state, buyer) {
  const options = []
  if (buyer && ['cancelled', 'expired'].includes(state)) options.push('paid_after_cancel')
  if (!buyer && state === 'filled') options.push('not_received', 'underpaid', 'chargeback')
  if (buyer) options.push('overpaid')
  return [...options, 'other']
}
export const endedOrder = (state) => ['filled', 'cancelled', 'refunded', 'expired'].includes(state)
export function reviewProgress(r) {
  if (r.state === 'closed') return reviewResults[r.result] || '已结束'
  if (r.claim?.state === 'pending') return '等待独立复核'
  if (r.agreement) return '等待交易对方确认'
  if (r.restricted) return '托管中 · 安全复核'
  if (r.phase === 'escrow')
    return (
      { reply: '等待交易对方回应', agreement: '等待发起人核对', staff: '托管中 · 客服核验' }[
        r.appeal?.stage
      ] || '托管中 · 客服核验'
    )
  return '售后核验中'
}
