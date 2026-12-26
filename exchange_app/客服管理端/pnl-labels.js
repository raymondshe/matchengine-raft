export const targetState = {
  armed: '监控中',
  profit: '止盈触发',
  loss: '止损触发',
  cancelled: '已取消',
  changed: '持仓变化',
  expired: '已到期',
  replaced: '已修改',
  restricted: '账户受限',
  manual: '手动全平',
  fees: '费率变化'
}
export const triggerSource = { mark: '标记价', contract: '本站最新成交价' }
export const executionState = { running: '平仓中', done: '执行结束', stopped: '执行停止' }
export const targetLine = (p) =>
  [p.profit ? '止盈 +' + p.profit : '', p.loss ? '止损 −' + p.loss : ''].filter(Boolean).join(' / ')
