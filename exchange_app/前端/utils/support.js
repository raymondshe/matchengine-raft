import {checkParts} from '../../shared/security/deposit-check.js'
export const receiptNames = {
  earn:'活期赚币凭证',
  wallet_pay:'站内收付回执',
  position_guard:'合约保护凭证',
  outbound:'转出保护凭证',
  reserve:'钱包冻结凭证',
  pnl_target:'盈亏全平凭证',
  scaled:'分批委托凭证',
  spot_grid:'现货网格凭证',
  twap:'分时委托凭证',
  trade_cooling:'交易冷静期凭证',
  disconnect:'断线保护凭证',
  futures_income:'合约收支凭证',
  position_reduce:'同向减仓凭证',
  position_reverse:'合约反手凭证',
  position_leverage:'持仓杠杆调整',
  invite:'邀请返佣凭证',
  vip:'VIP 返费凭证',
  xlan:'星澜币权益凭证',
  launchpool:'XLAN 奖励池凭证',
  xlan_drop:'持币空投凭证',
  margin_exit:'逐仓结算凭证',
  funding_cover:'资金费补足凭证',
  margin_limit:'逐仓杠杆设置',
  margin_interest:'逐仓利息凭证',
  wallet_repay:'多账户还款凭证',
  exit_ladder:'分档止盈止损凭证',
  statement:'账单导出回执',
  margin_call:'逐仓风险通知',
  margin_topup:'逐仓自动补仓',
  perp_condition:'合约条件开仓',
  convert_small:'小额兑换凭证',
  convert: '闪兑成交',
  deposit: '充值回执',
  deposit_check: '充值未到账查询',
  withdrawal: '提币回执',
  transfer: '划转回执',
  liquidation:'强平凭证',
  order: '交易委托'
}
export const supportLanes = { all: '全部', open: '处理中', closed: '已结束' }
export const receiptGroups = {
  资金: {deposit:'充值',deposit_check:'未到账查询',withdrawal:'提币',transfer:'划转',wallet_pay:'站内收付',earn:'赚币',convert_small:'小额兑换',reserve:'钱包冻结'},
  交易: {order:'委托',disconnect:'断线保护',scaled:'分批委托',spot_grid:'现货网格',twap:'分时委托',pnl_target:'盈亏全平',futures_income:'合约收支',convert:'闪兑',perp_condition:'条件单',exit_ladder:'分档止盈止损',position_leverage:'杠杆',liquidation:'强平',margin_exit:'逐仓结算',wallet_repay:'多账户还款',margin_interest:'逐仓利息',funding_cover:'资金费补足',position_reduce:'同向减仓',position_reverse:'合约反手'},
  账户: {margin_limit:'逐仓杠杆',outbound:'转出保护',trade_cooling:'交易冷静期',position_guard:'合约保护',margin_topup:'自动补仓',margin_call:'风险通知',xlan:'平台币',vip:'VIP 返费',invite:'邀请返佣',launchpool:'XLAN 奖励池',xlan_drop:'持币空投',statement:'导出账单'}
}
export function receiptQuantity(row){
  if(row.key.type==='deposit_check')return row.state==='credited'?row.amount+' '+row.asset:row.asset+' 充值查询'
  if(row.key.type==='pnl_target')return 'U 本位合约 · 盈亏全平'
  if(row.key.type==='outbound')return (row.asset==='ALL'?'全部币种':row.asset)+' · 第 '+row.amount+' 次变更'
  if(row.key.type==='disconnect')return row.amount+' 笔委托'
  if(row.key.type==='trade_cooling')return (row.state==='futures'?'合约开仓':'杠杆借款')+' · '+row.amount+' 天'
  if(row.key.type==='futures_income')return (row.state==='income'?'+':'')+row.amount+' '+row.asset
  if(['position_reduce','position_reverse'].includes(row.key.type))return row.asset+'/USDT · '+row.amount+' '+row.asset
  if(row.key.type==='position_leverage')return row.amount==='0'?'保证金保持不变':'保证金变动 '+row.amount+' USDT'
  if(row.key.type==='invite')return row.amount==='0'?'本笔未到账':'资金到账 '+row.amount+' '+row.asset
  if(row.key.type==='vip')return row.amount==='0'?'本笔未返费':'资金到账 '+row.amount+' '+row.asset
  if(row.key.type==='funding_cover')return '合约补足 · '+row.amount+' USDT'
  if(row.key.type==='margin_limit')return row.asset+'/USDT · 杠杆上限 '+row.amount+'×'
  if(row.key.type==='margin_interest')return row.wallet.split(':')[1]+' 逐仓 · '+row.amount+' '+row.asset
  if(row.key.type==='wallet_repay')return row.amount+' 笔还款'
  if(row.key.type==='margin_exit')return row.asset+'/USDT · '+(row.state==='closed'?'已平仓':'已还清')
  if(row.key.type==='convert_small')return '现货到账 '+row.amount+' '+row.asset
  if(row.key.type==='launchpool')return row.state==='settle' && row.amount==='0'?'本期无奖励':(row.state==='settle'?'奖励到账 ':row.state==='stake'?'投入 ':'赎回 ')+row.amount+' '+row.asset
  if(row.key.type==='xlan_drop')return row.amount==='0'?'未产生入账':'现货到账 '+row.amount+' '+row.asset
  if(row.key.type==='position_guard')return row.asset+'/USDT · 标记价 '+row.amount
  if(row.key.type==='margin_call')return '采样标记价 '+row.amount+' '+row.asset
  return row.amount+' '+row.asset
}
export function receiptFromRoute(o = {}) {
  if(o.receiptType==='deposit_check' && typeof o.reference==='string'){
    const key={type:o.receiptType,id:o.reference.replace(/%3a/ig,':')}
    return !('network' in o || 'entry' in o) && checkParts(key) ? key : null
  }
  if (
    !Object.prototype.hasOwnProperty.call(receiptNames, o.receiptType) ||
    typeof o.reference !== 'string' ||
    !/^[A-Za-z0-9:_-]{1,128}$/.test(o.reference)
  )
    return null
  const key = { type: o.receiptType, id: o.reference }
  if (key.type === 'deposit') {
    if (
      !['ERC20', 'TRC20', 'BTC', 'BSC', 'SOL'].includes(o.network) ||
      (!/^(0|[1-9]\d*)$/.test(String(o.entry)) &&
        !(String(o.entry) === '-1' && ['ERC20', 'BSC'].includes(o.network))) ||
      !Number.isSafeInteger(Number(o.entry))
    )
      return null
    Object.assign(key, { network: o.network, index: Number(o.entry) })
  }
  return key
}
export function sameReceipt(a, b) {
  return !!a && !!b && a.type === b.type && a.id === b.id && a.network === b.network && a.index === b.index
}
export function confirmedThrough(value, through) {
  const v = String(value),
    t = String(through)
  return (
    /^[1-9]\d*$/.test(v) && /^[1-9]\d*$/.test(t) && (v.length < t.length || (v.length === t.length && v <= t))
  )
}
export function validInbox(r, owner, lane, chosen) {
  return (
    !!owner &&
    r?.owner === owner &&
    r.scope === 'mine' &&
    r.lane === lane &&
    Array.isArray(r.items) &&
    r.items.every((t) => t.uid === owner && typeof t.id === 'string') &&
    (r.next === null || typeof r.next === 'string') &&
    (r.selected === null || (r.selected?.uid === owner && r.selected.id === chosen))
  )
}

// A chat acknowledges a message when its end is inside both the room and the screen.
export function messageEndVisible(room, message, height) {
  return (
    Number.isFinite(height) &&
    height > 0 &&
    room?.height > 0 &&
    message?.height > 0 &&
    message.bottom > Math.max(0, room.top) &&
    message.bottom <= Math.min(room.bottom, height) + 3
  )
}
