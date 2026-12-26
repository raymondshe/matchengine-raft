import {checkLine,checkSummary,validDepositCheck,solidStatusLabel} from '../shared/security/deposit-check.js'
import {feeCostModel} from '../shared/security/fee-costs.js'
import {partialOrderLabel} from '../shared/security/exit-review.js'
import {reviewFacts} from './exit-review.js'
import {disconnectSide,disconnectResult,disconnectState} from './disconnect.js'
import {targetState,triggerSource,executionState,targetLine} from './pnl-labels.js'
import {guardStates,guardFields} from './position-guard.js'
import {rollReasons} from '../shared/security/earn-reinvest.js'
import {earnRate,earnStates} from './earn-rules.js'
import {xlanState,xlanLimit} from './xlan.js'
import {paidFeeText} from './fee-format.js'
import {balanceSizeFields,quoteOrderFields} from './spot-deliveries.js'
import { el, date, beijingTime, bookPricing } from './ui.js'
const {proof:costProof}=feeCostModel()
const statementState=s=>({generating:'生成中',ready:'可下载',expired:'下载已过期',failed:'生成失败'})[s]||s
const dropState=s=>s==='credited'?'已到账':'不足最小单位'
const exitState=s=>s==='closed'?'已平仓':'已还清'
const inviteStates={credited:'已到账',zero:'比例为零',dust:'低于入账精度',excluded:'未满足条件'}
const launchStates={stake:'已投入',redeem:'已赎回',settle:'已结算'}
import {coverName} from './funding-cover.js'
const names = { deposit_check:'充值未到账查询',funding_cover:'资金费补足凭证',margin_limit:'逐仓杠杆设置',margin_interest:'逐仓利息凭证',disconnect:'断线保护凭证',exit_ladder:'分档止盈止损凭证',wallet_repay:'多账户还款凭证',launchpool:'XLAN 奖励池凭证',position_reduce:'同向减仓凭证',invite:'邀请返佣凭证',pnl_target:'盈亏全平凭证',reserve:'钱包冻结凭证',scaled:'分批委托凭证',outbound:'转出保护凭证',spot_grid:'现货网格凭证',twap:'分时委托凭证',trade_cooling:'交易冷静期凭证',futures_income:'合约收支凭证',convert_small:'小额兑换凭证',position_reverse:'合约反手凭证',vip:'VIP 返费凭证',margin_exit:'逐仓结算凭证',xlan_drop:'持币空投凭证',position_guard:'合约保护凭证',earn:'活期赚币凭证',position_leverage:'持仓杠杆调整',wallet_pay:'站内收付回执',xlan:'星澜币权益凭证',statement:'账单导出回执',margin_call:'逐仓风险通知', margin_topup:'逐仓自动补仓', perp_condition:'合约条件开仓', convert: '闪兑成交', deposit: '充值回执', withdrawal: '提币回执', transfer: '划转回执', liquidation:'强平凭证', order: '交易委托' }
const states = { ...earnStates,futures:'合约开仓',margin:'杠杆借款',income:'收入',expense:'支出',counted:'已计成交额',dust:'低于入账精度',adjusted:'已调整',sent:'已付款',received:'已收款',call:'资产负债比预警',liquidation:'已触及强平线',applied:'已补仓',insufficient:'现货可用不足', armed:'等待触发',queued:'等待执行',triggered:'已提交子单',rejected:'触发后被拒',
  credited: '已入账',liquidated:'已强平结算',
  remainder: '尾数已累计',
  converted: '已兑换',
  transferred: '已划转',
  verify: '待邮箱确认',
  review: '待审核',
  sign: '待托管签名',
  broadcast: '等待链上确认',
  done: '已到账',
  refunded: '已退回',
  cancelled: '已撤销',
  declined: '审核退回',
  open: '挂单中',
  expired: '已到期',
  expired_in_match: '自成交保护到期',
  filled: '已成交'
}
const wallet = w => ({
  earn:'活期赚币', funding: '资金账户', spot: '现货账户', futures: '合约账户', withdrawal: '提币冻结',
  margin: '全部逐仓', merchant_bond: 'U 商履约保证金', lending: '借贷池', convert_inventory: '闪兑库存'
})[w] || (w?.startsWith('margin:') ? '逐仓 ' + w.slice(7) : w)
const drawingTools={exchangeRangeRuler:'区间量尺',segment:'趋势线',horizontalStraightLine:'水平线',priceChannelLine:'价格通道',fibonacciLine:'斐波那契回撤',
      rayLine:'射线',straightLine:'延长线',verticalStraightLine:'垂直线',horizontalRayLine:'水平射线',parallelStraightLine:'平行线'}
export const drawingTitle=d=>drawingTools[d.tool]+' · 锚点 '+'ABC'[d.point]

function checkFacts(card) {
  const {key,current:f,initial}=card
  if(!validDepositCheck(key,f) || !validDepositCheck(key,initial))
    return [['核对失败','本次查询内容不完整，请重新读取。']]
  const lines=[
    ['当前结果',checkSummary(f)],
    ['充值网络',f.network+' · '+f.asset+' · 资金账户'],
    ['咨询时记录',date(card.recordedAt/1000)+' · '+checkSummary(initial)+(initial.chainReview?' · 链上复核':'')],
    ['顾客提供的哈希',f.txid],
    ['核对范围','仅限该顾客的入账记录。哈希本身不能证明转账归属。']
  ]
  if(f.chainReview)lines.push(['链上复核','相关资金受限'])
  if(f.matched){
    lines.push(['匹配记录',f.matched+' 笔'+(f.matched>6?' · 以下为最近 6 笔':'')])
    for(const r of f.lines){
      const text=[checkSummary(r),checkLine(r,f.network),date(r.created)]
      if(r.native && r.native!==r.amount)text.push('链上转入 '+r.native+' '+r.asset)
      if(r.remainder && r.remainder!=='0')text.push('累计尾数 '+r.remainder+' '+r.asset)
      if(r.carried!=='0')text.push('历史尾数结转 '+r.carried+' '+r.asset)
      if(r.solidStatus)text.push(solidStatusLabel[r.solidStatus])
      lines.push(['记录 #'+r.seq,text.join(' · ')])
    }
  }
  return lines
}
export function receiptPanel(card, open, onToggle) {
  if(card.key.type==='deposit_check')return renderPanel(card,open,onToggle,checkFacts(card))
  const f = card.current || card.initial,
    key = card.key,
    coin = f.asset,
    lines = [
      ['当前状态', key.type==='xlan'?xlanState(f.state):key.type==='statement'?statementState(f.state):states[f.state] || f.state],
      [key.type==='margin_call'?'采样标记价':'数量', f.amount + ' ' + coin],
      ['业务编号', key.id],
      ['记录时间', date(f.created)]
    ]
  if(key.type==='order' && partialOrderLabel(f))lines[0]=['当前状态', partialOrderLabel(f)]
  if(key.type==='earn'){
    lines.push(['产品编号',f.product],['年化奖励率',earnRate(f.bps)],['结算至',beijingTime(f.through*1000)],
      [f.state==='subscribe'?'扣款账户':'到账账户',wallet(f.account)],[f.roll?'奖励合计':'现货奖励',f.reward+' '+f.asset])
    if(f.roll)lines.push(['复投结果',rollReasons[f.roll.reason]],['复投至活期',f.roll.amount+' '+f.asset],['留在现货',f.roll.spot+' '+f.asset])
    if(f.debit)lines.push(['本金流水','#'+f.debit+' → #'+f.credit])
    if(f.rewardCredit)lines.push(['奖励流水','#'+f.rewardCredit])
  }
  if(key.type==='invite'){
    lines[0]=['当前状态',inviteStates[f.state]]
    lines[1]=[f.direction==='friend'?'好友返费':'邀请返佣',f.amount+' '+coin]
    lines.push(['成交市场',{spot:'现货',perp:'永续',margin:'逐仓'}[f.market]],['本方比例',f.pct+'%'])
    if(f.movement)lines.push(['资金流水','#'+f.movement])
  }
  if(key.type==='vip'){
    lines[1]=['资金返费',f.amount+' '+coin]
    lines.push(['成交市场',f.symbol+'/USDT · '+wallet(f.wallet)],['成交序号','#'+f.fill],['原委托编号',f.order],
     ['会员等级','VIP '+f.level+' · '+f.percent+'%'],['成交额',f.volume+' USDT'],['实收净手续费',f.basis+' '+coin])
    if(f.movement)lines.push(['资金流水','#'+f.movement])
  }
  if(key.type==='position_reduce'){
    lines[0]=['减仓方向',f.symbol+'/USDT · '+(f.state==='long'?'减多仓':'减空仓')]
    lines[1]=['减仓数量',f.amount+' '+f.symbol+' · '+f.positions+' 笔仓位']
    lines.push(['分配方式',{oldest:'先开先平',newest:'后开先平',proportional:'等比例'}[f.allocation]],
      ['平仓均价',f.average+' USDT · '+f.count+' 笔成交'],['实现盈亏',f.pnl+' USDT'],
      ['释放保证金',f.margin+' USDT'],['实付手续费',f.fee+' USDT · '+f.bnbFee+' BNB'])
  }
  if(key.type==='position_reverse'){
    lines[0]=['开仓方向',f.symbol+'/USDT · '+(f.state==='long'?'空转多':'多转空')+' · '+f.leverage+'×']
    lines.push(['原仓编号',f.contract],['平仓委托',f.closeOrder],['平仓均价',f.closeAverage+' USDT · '+f.closeCount+' 笔'],
     ['平仓盈亏',f.pnl+' USDT'],['平仓费',f.closeFee+' USDT · '+f.closeBnb+' BNB'],['反向委托',f.openOrder],
     ['开仓均价',f.openAverage+' USDT · '+f.openCount+' 笔'],['新仓保证金',f.margin+' USDT'],['开仓费',f.openFee+' USDT · '+f.openBnb+' BNB'])
  }
  if(key.type==='exit_ladder'){
    lines[0]=['分档止盈止损',f.asset+'/USDT · '+(f.side==='long'?'平多':'平空')+' '+f.amount+' '+f.asset]
    lines[1]=['触发依据', (f.workingType==='mark'?'标记价':'最新成交价')+' · '+(f.state==='armed'?'有待触发档位':'条件已结束')]
    f.levels.forEach((l,i)=>{
      const a=f.activity[i]
      lines.push(['第 '+l.tier+' 档 · '+l.quantity+' '+f.asset,'止盈 '+(l.takeProfit||'—')+' · 止损 '+(l.stopLoss||'—')],
        ['执行情况','已成交 '+a.filled+' · 挂单 '+a.resting+' · '+a.pending+' 笔待触发'])
    })
    if(card.initial&&card.recordedAt) lines.push(['咨询时记录',date(card.recordedAt/1000)+' · '+(card.initial.state==='armed'?'有待触发档位':'条件已结束')])
  }
  if(key.type==='funding_cover'){
    lines[0]=['授权状态',coverName(f.state)]
    lines[1]=['实际补足',f.amount+' USDT']
    lines[3]=['授权时间',beijingTime(f.armedMs)]
    lines.push(['永续合约',f.symbol+'/USDT'],['结算时间',beijingTime(f.endsMs)],['来源账户',wallet(f.source)],['补足上限',f.cap+' USDT'])
    if(f.expected!=null)lines.push(['当期应付',f.expected+' USDT'])
    if(f.credit)lines.push(['资金流水','#'+f.debit+' → #'+f.credit])
    if(card.initial?.state && f.state!==card.initial.state)lines.push(['咨询时状态',coverName(card.initial.state)])
  }
  if(key.type==='margin_limit'){
    lines[0]=['操作',f.state==='lowered'?'下调上限':'上调上限']
    lines[1]=['杠杆上限', f.previous+'× → '+f.factor+'×']
    lines[3]=['生效时间',beijingTime(f.changedMs)]
    lines.push(['逐仓交易对',f.symbol+'/USDT'],['设置版本','#'+f.revision])
  }
  if(key.type==='margin_interest'){
    lines[0]=['借还操作',({borrow:'借入',repay:'还款',opening:'期初结转'})[f.state]]
    lines[1]=['借还金额',f.amount+' '+f.asset]
    lines[3]=['入账时间',beijingTime(f.created*1000)]
    lines.push(['逐仓交易对',f.symbol+'/USDT'])
    if(f.state==='opening')lines.push(['期初欠息',f.opening+' '+f.asset])
    else lines.push(['上笔欠息',f.before+' '+f.asset],['本次新增利息',f.accrued+' '+f.asset],['本次已付利息',f.paid+' '+f.asset])
    lines.push(['入账后欠息',f.after+' '+f.asset])
    if(f.movement)lines.push(['钱包流水','#'+f.movement])
    if(f.batch)lines.push(['还款批次',f.batch])
  }
  if(key.type==='wallet_repay'){
    lines[0]=['还款结果',f.state==='cleared'?'全部还清':'已还款']
    lines[1]=['本批明细',f.amount+' 笔 · 还清 '+f.cleared+' 笔']
    for(const p of f.items)lines.push([p.symbol+' 逐仓',p.paid+' '+p.asset],['还款流水','#'+p.movement],['偿还本金',p.principal+' '+p.asset],['偿还利息',p.interest+' '+p.asset],['还款编号',p.repayment])
    if(card.recordedAt)lines.push(['咨询时记录',date(card.recordedAt/1000)+' · '+f.amount+' 笔还款'])
  }
  if(key.type==='margin_exit'){
    lines[0]=['逐仓账户',f.symbol+'/USDT']
    lines[1]=['结算结果',exitState(f.state)+(f.settle?' · '+f.settle:'')]
    lines.push(['结余去向',f.sweep?'转回现货':'保留逐仓'])
    if(f.trade)lines.push(['原委托编号',f.trade.order],['实际成交',(f.trade.side==='buy'?'买入 ':'卖出 ')+f.trade.quantity+' '+f.symbol],
      ['成交额',f.trade.cash+' USDT'],['原币手续费',f.trade.fee+' '+f.trade.feeAsset],['成交笔数',String(f.trade.fills)])
    for(const l of f.legs){
      lines.push([l.asset+' 归还',l.paid],['其中利息',l.interest])
      if(l.repayment)lines.push(['还款编号',l.repayment])
      if(l.credit)lines.push(['转至现货',l.transferred+' '+l.asset],['现货流水','#'+l.credit])
    }
  }
  if(key.type==='launchpool'){
    lines[0]=['奖励池状态',launchStates[f.state]]
    lines[1]=[f.state==='settle'?'现货奖励':'本次数量',f.amount+' '+f.asset]
    lines.push(['活动编号',f.pool],['奖励币种',f.rewardAsset])
    if(f.state==='settle')lines.push(['到期解锁',f.unlocked+' XLAN'])
    if(f.lockMove)lines.push(['资金账户流水','#'+f.lockMove])
    if(f.credit)lines.push(['现货奖励流水','#'+f.credit])
  }
  if(key.type==='xlan_drop'){
    lines[0]=['分配结果',dropState(f.state)]
    lines[1]=['现货到账',f.amount+' '+f.asset]
    lines.push(['活动编号',f.campaign],['预算',f.budget+' '+f.asset],['计入上限',f.cap+' XLAN'],
      ['持仓统计开始',beijingTime(f.startMs)],['统计截止',beijingTime(f.endMs)],['现货流水',f.credit?'#'+f.credit:'无资金变动'],['快照摘要',f.commitment])
  }
  if(key.type==='position_guard'){
    lines[0]=['处理结果',guardStates[f.state]]
    lines[1]=['自动追加',f.amount+' USDT']
    lines.push(...guardFields(f))
  }
  if(key.type==='position_leverage'){
    lines[1]=['杠杆倍数',f.previous+'× → '+f.target+'×']
    lines.push(['合约',f.symbol+'/USDT · '+(f.side==='long'?'多仓':'空仓')],['仓位编号',f.contract],
      ['保证金',f.marginBefore+' → '+f.marginAfter+' USDT'],['核对标记价',f.mark],
      ['本方强平触发价',(f.triggerBefore || '—')+' → '+(f.triggerAfter || '—')],['资金流水',f.movement?'#'+f.movement:'未变动'])
  }
  if(key.type==='wallet_pay'&&f.refund){
    lines[0]=['当前状态',f.state==='sent'?'已退款':'退款到账']
    lines.push(['原单号',f.refund.original],['原收款',f.refund.total+' '+f.asset],['此前已退',f.refund.prior+' '+f.asset],
      ['本笔后累计已退',f.refund.cumulative+' '+f.asset],['本笔后可退',f.refund.remaining+' '+f.asset])
  }
  if(key.type==='wallet_pay')lines.push(['付款 UID',f.sender],['收款 UID',f.recipient],['咨询方流水','#'+f.movement],['手续费',f.fee+' '+f.asset])
  if(key.type==='xlan'){
    lines.splice(1,1,['交易账户',wallet(f.wallet)])
    lines.push(['成交',f.symbol+'/USDT · #'+f.fill],['原委托编号',f.order],
      ['成交时设置',f.mode==='auto'?'自动抵扣':'只累积'],['原币扣费',f.paid+' '+f.feeAsset],
      ['星澜币变动',f.delta+' XLAN'],['资金账户返还',f.refund+' '+f.feeAsset])
    if(f.rulesRevision)lines.push(['规则版本','#'+f.rulesRevision],['抵扣限制',xlanLimit(f.limitedBy)])
    if(f.rate!=='0' && f.feeAsset!=='USDT')lines.push(['每单位折算',f.rate+' USDT'])
  }
  if(key.type==='statement'){
    const s=f.statement
    lines.push(['账单类型',s.kind==='trades'?'成交明细':'资产流水'],[s.zone==='UTC'?'UTC':'北京时间',s.startDate+' 至 '+s.endDate],
      ['账户与币种',(s.account?wallet(s.account):'全部账户')+' · '+(s.asset||'全部')],['明细条数',s.rows])
  }
  if (key.type==='liquidation' && f.adlRole) lines.push(['自动减仓抵减',f.adlAbsorbed+' USDT'],['客户仓位',{liquidated:'触发强平',reduced:'被自动减仓',carried:'接续持有'}[f.adlRole]])
  if (key.type==='liquidation') lines.push(['强平标记价',f.mark+' USDT'],['实际结算价',f.exit+' USDT'],
    ['客户结算盈亏',f.realized+' USDT'],['客户基金到账',f.myCredit+' USDT'],['未覆盖差额',f.uncovered+' USDT'])
  if(key.type==='margin_call' && f.marginCall) lines.push(['交易对',f.marginCall.symbol+'/USDT'],['触发时资产负债比',f.marginCall.ratio+'×'],['当时负债折合',f.marginCall.debtValue+' USDT'])
  if (key.type==='margin_topup' && f.topUp) lines.push(['交易对',f.topUp.symbol+'/USDT'],['现货划入',f.topUp.quotePaid+' USDT · '+f.topUp.basePaid+' '+f.topUp.symbol],['标记价',f.topUp.markPrice+' USDT'],['资产负债比',f.topUp.beforeRatio+'× → '+f.topUp.afterRatio+'×'],['授权版本',f.topUp.policyRevision])
  if(key.type==='outbound'){
    lines[0]=['转出保护',({lock:'锁定转出',limit:'修改限额',cancel:'撤回变更'})[f.state]||f.state]
    lines[1]=['变更范围',(f.asset==='ALL'?'全部币种':f.asset)+' · 第 '+f.amount+' 次']
    lines.push(['原定生效',beijingTime(f.starts*1000)])
    if(f.ends)lines.push(['自动解除',beijingTime(f.ends*1000)])
    lines.push(['隐私保护','凭证不含个人限额与转出明细'])
  }
  if(key.type==='reserve'){
    const title={launch:'XLAN 奖励池',order:'交易挂单',condition:'条件委托预留',proceeds:'组合委托所得',position:'合约保证金',convert:'限价闪兑',ad:'卖币广告库存',escrow:'C2C 订单托管',withdrawal:'提币及手续费',bond:'U 商保证金'}
    lines[0]=['冻结明细',f.state==='reserved'?'占用中':'占用已结束']
    lines[1]=['当前占用',f.amount+' '+coin]
    lines.push(['占用来源',title[f.source]],['账户',wallet(f.wallet)])
    if(f.symbol)lines.push(['相关币种',f.symbol])
    if(card.initial)lines.push(['咨询时占用',card.initial.amount+' '+coin])
    lines.push(['核对提示','占用结束后资金可能已成交、结转或退回，请结合业务回执核对。'])
  }
  if(key.type==='pnl_target'){
    lines[0]=['盈亏全平',targetState[f.state]||f.state]
    lines[1]=['盈亏条件',targetLine(f)+' USDT']
    lines.push(['参考价格',triggerSource[f.source]],['到期时间',beijingTime(f.expiry)])
    if(card.initial)lines.push(['咨询时状态',targetState[card.initial.state]])
    if(f.batch)lines.push(['触发盈亏',f.observed+' USDT'],['平仓批次',f.batch],['执行进度',executionState[f.execution]+' · '+f.residual+' 笔有余仓'])
    if(f.reason)lines.push(['最新说明',f.reason])
  }
  if(key.type==='scaled'){
    lines[0]=['分批委托',({active:'挂单中',filled:'全部成交',partial:'部分成交后结束',closed:'未成交结束'})[f.state]||f.state]
    lines[1]=['交易账户',wallet(f.wallet)+' · '+(f.side==='buy'?'买入':'卖出')+(f.intent==='close'?'平仓':'')]
    lines.push(['委托区间',f.lower+' – '+f.upper+' USDT'],['已成 / 总量',f.filled+' / '+f.amount+' '+coin],['挂单进度',f.parts+' 档 · 挂单 '+f.open+' 笔'])
  }
  if(key.type==='spot_grid'){
    lines[0]=['现货网格',({active:'运行中',stopped:'已停止',protected:'保护停止',failed:'补单受阻',completed:'已完成',expired:'已到期'})[f.state]||f.state]
    lines[1]=['每格卖出量',f.amount+' '+coin]
    lines.push(['价格区间',f.lower+' – '+f.upper+' USDT'],['档位与轮次',f.grids+' 格 · 每格 '+f.rounds+' 轮'],['执行进度','配对 '+f.completed+' 轮 · 在挂 '+f.open+' 笔'])
  }
  if(key.type==='disconnect'){
    lines[0]=['当前状态',disconnectState(f.state)]
    lines[1]=['已撤 / 所选',f.cancelled+' / '+f.amount+' 笔']
    lines.push(['超时设置',f.seconds+' 秒'],['保护截止',beijingTime(f.deadlineMs)],['处理时间',f.endMs?beijingTime(f.endMs):'待处理'])
    for(const o of f.orders)lines.push([disconnectSide(o),'#'+o.id.slice(0,8)+' · '+disconnectResult(o.result)+(o.result.applied?' '+o.asset:'')])
  }
  if(key.type==='twap'){
    lines[0]=['分时委托',({running:'执行中',paused:'已暂停',filled:'全部成交',expired:'未成交',partial:'部分成交',stopped:'已停止',cancelled:'已取消'})[f.state]||f.state]
    lines[1]=['成交 / 总量',f.filled+' / '+f.amount+' '+coin]
    lines.push(['执行进度',f.done+' / '+f.parts+' 期'],['限价',(f.intent==='close'?'只减仓 · ':'')+(f.side==='buy'?'买入 ':'卖出 ')+f.price+' USDT'],['均价',(f.average||'—')+' USDT'])
  }
  if (key.type==='trade_cooling'){
    lines[0]=['限制范围',f.state==='futures'?'合约开仓':'杠杆借款']
    lines[1]=['期限',f.amount+' 天 · 不能提前解除']
    lines.push(['开始',beijingTime(f.startedMs)],['结束',beijingTime(f.untilMs)])
    if(f.state==='futures')lines.push(['撤回开仓委托',f.orders+' 笔'],['撤回条件开仓',f.conditions+' 笔'])
  }
  if (key.type==='futures_income'){
    lines[1]=['合约收支',(f.state==='income'?'+':'')+f.amount+' '+coin]
    lines.push(['入账原因',f.reason],['流水关联号',f.ref])
  }
  if (key.type==='convert_small'){
    lines.push(['支付账户',wallet(f.payWallet)],['到账账户',wallet(f.receiveWallet)],['服务费',f.fee+' '+f.asset])
    for(const item of f.items)lines.push([item.asset+' 兑换',item.pay+' → '+item.receive+' '+f.asset+' · 费用 '+item.fee+' '+f.asset],['成交编号',item.fill])
  }
  if (key.type==='convert') lines.push(['支付',f.paidAmount+' '+f.paidAsset],['支付账户',wallet(f.payWallet)],['到账账户',wallet(f.receiveWallet)])
  if (f.from) lines.push(['划转路径', wallet(f.from) + ' → ' + wallet(f.to)])
  if (key.type==='perp_condition') {
    lines.push(['合约方向',f.side==='buy'?'条件开多':'条件开空'],['触发条件',(f.workingType==='mark'?'标记价':'成交价')+(f.direction==='above'?' ≥ ':' ≤ ')+f.triggerPrice+' USDT'])
    if(f.observation)lines.push(['实际触发行情',f.observation[f.workingType].price+' USDT'])
    if(f.child)lines.push(['子单',f.child.id],['子单已成交',f.child.filled+' '+coin])
    if(f.reason)lines.push(['原因',f.reason])
  }
  if (f.wallet && key.type==='order')
    lines.push(
      ['委托', wallet(f.wallet) + ' · ' + (f.side === 'buy' ? '买入' : '卖出') + ' · ' + f.price + ' USDT'],
      ['成交 / 余量 / 保护到期', [f.filled, f.remaining, f.prevented].join(' / ') + ' ' + coin]
    )
  if (key.network || f.network) lines.push(['网络', key.network || f.network])
  if (key.index === -1) lines.push(['转入方式', '原生币直接转入'])
  else if (key.index != null) lines.push(['记录序号', String(key.index)])
  if (f.height != null) lines.push([key.network === 'SOL' ? '槽位' : '区块', String(f.height)])
  if (f.native) lines.push(['链上转入', f.native + ' ' + coin])
  if (f.remainder && f.remainder !== '0') lines.push(['累计尾数', f.remainder + ' ' + coin])
  if (f.carried && f.carried !== '0') lines.push(['历史尾数结转', f.carried + ' ' + coin])
  if (f.blockHash) lines.push(['区块哈希', f.blockHash])
  if (f.solidStatus) lines.push(['固化凭证', {verified:'已核对固化区块',pending:'历史凭证待核验',review:'入账凭证复核中'}[f.solidStatus] || '待核对'])
  if (f.commission) lines.push(['成交手续费',paidFeeText(f.commission)],['成交费用减免',f.commission.waived+' '+(f.commission.waivedAsset || f.commission.asset)])
  if(key.type==='order' && f.feeCosts)lines.push(...costProof(f.feeCosts))
  if(f.iceberg){
    const v=f.iceberg
    lines.push(['冰山委托','第 '+v.part+' / '+v.parts+' 段 · 每段最多 '+v.icebergQty+' '+coin])
    if(f.state==='open')lines.push(['盘口展示 / 隐藏',v.visibleQty+' / '+v.hiddenQty+' '+coin])
    for(const step of v.refills||[])lines.push(['第 '+step.part+' 段补量',date(step.atMs/1000)+' · 展示 '+step.visibleQty+' · '+(step.fill?'成交 #'+step.fill:'自成交保护 #'+step.prevention)])
  }
  if(f.spotPeg)lines.push(['现货盘口取价',(f.spotPeg.pegPriceType==='PRIMARY_PEG'?'排队价':'对手价')+' · 第 '+f.spotPeg.level+' 档 · '+f.spotPeg.peggedPrice+' USDT · 盘口 #'+f.spotPeg.bookRevision])
  if(f.drawingOrigin) {
    const o=f.drawingOrigin, d=o.drawing
    lines.push(['原始画线取价',drawingTitle(d)+' · '+o.price+' USDT'],['锚点时间',date(d.atMs/1000)])
  }
  if(f.balanceSizing)lines.push(...balanceSizeFields(f.balanceSizing))
  if(f.quoteOrder)lines.push(...quoteOrderFields(f.quoteOrder,coin,f.side))
  if (f.marginCondition) {
    const g=f.marginCondition
    lines.push(['条件组',g.id],['条件组设单借入',g.borrowed+' '+g.asset],['本委托初始占用借款',g.legBorrowReserveAtPlacement+' '+g.asset])
  }
  if (f.closeSettlement) {
    const s=f.closeSettlement
    lines.push(...reviewFacts(s,key.id,coin,undefined,true))
    lines.push(['已关联平仓量',s.quantity+' '+coin],['已实现盈亏',s.realizedPnl+' USDT'],['释放保证金',s.margin+' USDT'],['合约可用余额变动',s.walletChange+' USDT'])
    if (s.bnbFee) lines.push(['合约实付 BNB 手续费',s.bnbFee+' BNB'])
    if (s.insurance!=='0') lines.push(['保险基金到账',s.insurance+' USDT'])
    if (!s.complete) lines.push(['未关联旧成交',s.unlinked+' '+coin])
  }
  if (f.fee != null && !['position_reduce','wallet_pay'].includes(key.type)) lines.push(['手续费', f.fee + ' ' + coin])
  if (f.priceMatch) lines.push(['盘口取价',bookPricing(f.priceMatch)])
  if (f.goodTillDate) lines.push(['自动撤单时间', beijingTime(f.goodTillDate)])
  if (f.expiry) {
    const asset=f.venue==='spot'&&f.side==='sell'?coin:'USDT'
    lines.push(['到期余量', f.expiry.quantity + ' ' + coin], ['到期解冻', f.expiry.released + ' ' + asset])
    if (f.expiry.repaid && f.expiry.repaid!=='0') lines.push(['其中自动还款', f.expiry.repaid+' '+asset])
  }
  if (f.chainReview) lines.push(['链上复核', '相关资金受限'])
  if (f.txHash) lines.push(['交易哈希', f.txHash])
  if (card.initial && card.recordedAt && key.type==='margin_exit')
    lines.push(['咨询时记录',date(card.recordedAt/1000)+' · '+exitState(card.initial.state)])
  if (card.initial && card.recordedAt && !['funding_cover','margin_limit','margin_interest','wallet_repay','margin_exit','exit_ladder','disconnect'].includes(key.type))
    lines.push([
      '咨询时记录',
      date(card.recordedAt / 1000) +
        ' · ' +
        (key.type==='order' && partialOrderLabel(card.initial) ? partialOrderLabel(card.initial) : key.type==='launchpool'?launchStates[card.initial.state]:key.type==='position_reduce'?(card.initial.state==='long'?'减多仓':'减空仓'):key.type==='position_reverse'?(card.initial.state==='long'?'空转多':'多转空'):key.type==='invite'?inviteStates[card.initial.state]:key.type==='xlan_drop'?dropState(card.initial.state):key.type==='position_guard'?guardStates[card.initial.state]:key.type==='xlan'?xlanState(card.initial.state):key.type==='statement'?statementState(card.initial.state):states[card.initial.state] || card.initial.state) +
        ' · ' +
        card.initial.amount +
        ' ' +
        card.initial.asset
    ])
  const initialClose = card.initial?.closeSettlement
  if (initialClose?.exitReview && card.recordedAt && initialClose.lastFill!==f.closeSettlement?.lastFill)
    lines.push(...reviewFacts(initialClose,key.id,coin).map(([key,value])=>['咨询时'+key,value]))
  if (initialClose && card.recordedAt) lines.push(['咨询时平仓结算',initialClose.quantity+' '+coin+' · 已实现盈亏 '+initialClose.realizedPnl+' USDT · 可用余额变动 '+initialClose.walletChange+' USDT'])
  if (initialClose?.bnbFee && card.recordedAt) lines.push(['咨询时合约 BNB 手续费',initialClose.bnbFee+' BNB'])
  if(key.type==='order' && card.initial?.feeCosts && card.recordedAt) {
    const atOpen=costProof(card.initial.feeCosts)
    if(JSON.stringify(atOpen)!==JSON.stringify(costProof(f.feeCosts)))lines.push(...atOpen.map(([k,v])=>['咨询时'+k,v]))
  }
  const initialFee = card.initial?.commission
  if (initialFee && card.recordedAt) {
    lines.push(['咨询时累计手续费',paidFeeText(initialFee)])
    if (initialFee.waived !== '0') lines.push(['咨询时累计减免',initialFee.waived+' '+(initialFee.waivedAsset || initialFee.asset)])
  }
  return renderPanel(card,open,onToggle,lines)
}
function renderPanel(card,open,onToggle,lines){
  const key=card.key
  const compact = ['funding_cover','margin_limit','margin_interest','disconnect','xlan','exit_ladder','wallet_repay','launchpool','invite','position_guard','xlan_drop','margin_exit','vip','position_reverse','position_reduce'].includes(key.type)
  const details = el(
    'details',
    { class: compact?'support-case-card guard-case':'support-case-card' },
    el('summary', {}, names[key.type]),
    el('dl', {}, ...lines.flatMap(([name, value]) => {
      const attrs=compact && ['业务编号','仓位编号','活动编号','快照摘要','咨询时记录','原委托编号','还款编号'].includes(name)?{class:'full-line'}:{}
      return [el('dt', attrs, name), el('dd', attrs, value)]
    }))
  )
  if (!card.current) details.append(el('small', {}, '显示咨询时保存的凭证，当前记录已归档。'))
  details.open = open
  details.addEventListener('toggle', () => {
    if (details.isConnected) onToggle(details.open)
  })
  return details
}
