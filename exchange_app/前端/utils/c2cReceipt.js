export const roles = { buyer: '买方', seller: '卖方', staff: '工作人员' }
export const destinations = {
  escrow: 'USDT 托管中',
  buyer: 'USDT 已划入买方资金账户',
  seller: 'USDT 已退回卖方可用余额',
  ad: 'USDT 已恢复至卖方广告库存'
}
export const eventNames = {
  fast_release: '广告方快速收币，等额保证金生效',
  fast_cancel: '广告方快速取消，等额保证金生效',
  create: '订单已创建并托管',
  paid: '买方标记已付款',
  testpay: '联调付款已到账',
  cancel: '买方取消订单',
  cancel_accept:'卖方同意取消',cancel_timeout:'取消确认到期',
  expiry: '付款到期',
  dispute: '提交申诉',
  appeal_withdrawn:'撤回申诉，恢复原订单',
  restriction: '账户安全复核',
  release: '卖方邮箱验证并放币',
  resolve_release: '申诉裁决放币',
  resolve_refund: '申诉裁决退回'
}
