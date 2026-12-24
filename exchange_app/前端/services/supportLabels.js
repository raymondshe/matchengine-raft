import {coverName} from '../utils/fundingCover.js'
import {targetStates} from '../utils/pnlTarget.js'
import {reserveLabels} from '../utils/portfolio.js'
import {states as gridStates} from '../utils/spotGrid.js'
import {states as twapStates} from '../utils/twap.js'
import {receiptStates} from '../utils/xlanDrops.js'
import {guardStates} from '../utils/positionGuard.js'
import {earnEvents} from '../utils/earn.js'
import {inviteStates} from '../utils/invite.js'
import {xlanStates} from '../utils/xlan.js'
import {conditionalStates} from '../utils/perpConditions.js'
import { stateName } from './platform.js'
import { withdrawalStates } from '../utils/withdrawal.js'
import {checkStates} from '../../shared/security/deposit-check.js'
export function supportState(type, state) {
  if(type==='deposit_check')return checkStates[state] || '待核对'
  if(type==='outbound')return {lock:'锁定转出',limit:'修改限额',cancel:'撤回变更'}[state]||state
  if(type==='reserve')return ({reserved:'占用中',released:'占用已结束'})[state]||reserveLabels[state]||state
  if(type==='pnl_target')return targetStates[state]||state
  if(type==='scaled')return {active:'挂单中',filled:'全部成交',partial:'部分成交后结束',closed:'未成交结束'}[state]||state
  if(type==='spot_grid')return gridStates[state]||state
  if(type==='twap')return twapStates[state]||state
  if(type==='disconnect')return {armed:'保护中',stopped:'主动关闭',fired:'超时已撤单',finished:'委托已结束'}[state] || state
  if(type==='trade_cooling')return {futures:'合约开仓',margin:'杠杆借款'}[state] || state
  if(type==='futures_income')return {income:'收入',expense:'支出'}[state] || state
  if(type==='position_reduce')return {long:'减多仓',short:'减空仓'}[state] || state
  if(type==='position_reverse')return {long:'空转多',short:'多转空'}[state] || state
  if(type==='invite')return inviteStates[state] || state
  if(type==='vip')return {counted:'已计成交额',dust:'低于入账精度',credited:'已返费'}[state] || state
  if(type==='exit_ladder')return state==='armed'?'有待触发档位':'条件已结束'
  if(type==='funding_cover')return coverName(state)
  if(type==='margin_limit')return {raised:'上调上限',lowered:'下调上限'}[state]||state
  if(type==='margin_interest')return {borrow:'借入',repay:'还款',opening:'期初负债'}[state] || state
  if(type==='wallet_repay')return state==='cleared'?'已还清':'已还款'
  if(type==='margin_exit')return {closed:'已平仓',repaid:'已还清'}[state] || state
  if(type==='launchpool')return {stake:'已投入',redeem:'已赎回',settle:'已结算'}[state]||state
  if(type==='xlan_drop')return receiptStates[state] || state
  if(type==='position_guard')return guardStates[state] || state
  if(type==='position_leverage')return '已调整'
  if(type==='earn')return earnEvents[state] || state
  if(type==='wallet_pay')return {sent:'已付款',received:'已收款',refunded:'已退款',refund_credit:'退款到账'}[state] || state
  if(type==='xlan')return xlanStates[state] || state
  if(type==='statement')return {generating:'生成中',ready:'可下载',expired:'下载已过期',failed:'生成失败'}[state]||state
  if(type==='margin_call')return state==='liquidation'?'已触及强平线':'已触及预警线'
  if(type==='margin_topup')return {applied:'已补仓',insufficient:'现货可用不足'}[state] || state
  if (type==='perp_condition') return conditionalStates[state] || state
  return (
    { converted: '已兑换', liquidated:'已强平结算',credited: '已入账', remainder: '尾数已累计', transferred: '已划转', verify: '待邮箱确认' }[state] ||
    (type === 'withdrawal' ? withdrawalStates[state] : stateName(state)) ||
    state
  )
}
