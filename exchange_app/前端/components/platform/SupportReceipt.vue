<template>
  <DepositCheck v-if="id.type==='deposit_check'" :key="id.id" :card="card" />
  <view v-else-if="facts" class="support-receipt">
    <view class="row-between"
      ><text class="strong">{{ receiptNames[id.type] }}</text
      ><text class="small">{{ status(facts) }}</text></view
    >
    <template v-if="id.type==='statement'">
      <text class="block receipt-amount">{{facts.statement.kind==='trades'?'成交明细':'资产流水'}} · {{facts.statement.rows}} 条</text>
      <text class="small block">{{facts.statement.startDate}} 至 {{facts.statement.endDate}} · {{facts.statement.zone==='UTC'?'UTC':'北京时间'}}</text>
      <text class="small block">{{facts.statement.account?walletName(facts.statement.account):'全部账户'}} · {{facts.statement.asset || (facts.statement.kind==='trades'?'全部交易对':'全部币种')}}</text>
    </template>
    <template v-else-if="id.type==='outbound'">
      <text class="block receipt-amount">{{ facts.asset==='ALL'?'全部币种':facts.asset }} · 第 {{facts.amount}} 次变更</text>
      <text class="small block">原定生效 {{beijing(facts.starts*1000)}}</text>
      <text v-if="facts.ends" class="small block">锁定至 {{beijing(facts.ends*1000)}}</text>
      <text class="small muted block">凭证不含个人限额和转出明细</text>
      <button class="text-btn" @click="livePage('outbound',{order:id.id,asset:facts.asset})">查看转出保护 ›</button>
    </template>
    <template v-else-if="id.type==='reserve'">
      <text class="block receipt-amount">{{reserveLabels[facts.source]}} · {{facts.amount}} {{facts.asset}}</text>
      <text class="small block">{{walletName(facts.wallet)}}{{facts.symbol?' · '+facts.symbol:''}}</text>
      <text v-if="facts.state==='released'" class="small muted block">原占用已结束，请核对成交、结转或退款流水。</text>
      <button class="text-btn reserve-lookup" @click="livePage('portfolio',{section:'reserve',mode:facts.wallet,asset:facts.asset})">查看当前冻结明细 ›</button>
    </template>
    <template v-else-if="id.type==='pnl_target'">
      <text class="block receipt-amount">{{summary(facts)}} USDT</text>
      <text class="small block">{{sources[facts.source]}} · 有效至 {{beijing(facts.expiry)}}</text>
      <text v-if="facts.batch" class="small block">触发盈亏 {{facts.observed}} USDT · {{executionStates[facts.execution]}} · {{facts.residual}} 笔有余仓</text>
      <text v-if="facts.reason" class="small block">{{facts.reason}}</text>
      <button class="text-btn" @click="livePage('pnlTarget',{order:id.id})">查看计划与平仓记录 ›</button>
    </template>
    <template v-else-if="id.type==='scaled'">
      <text class="block receipt-amount">{{facts.asset}}/USDT · {{facts.parts}} 档</text>
      <text class="small block">{{walletName(facts.wallet)}} · {{facts.side==='buy'?'买入':'卖出'}}{{facts.intent==='close'?'平仓':''}} · {{facts.lower}} – {{facts.upper}}</text>
      <text class="small block">已成 {{facts.filled}} / {{facts.amount}} {{facts.asset}} · 挂单 {{facts.open}} 笔</text>
      <button class="text-btn" @click="livePage('scaled',{order:id.id})">查看整批委托 ›</button>
    </template>
    <template v-else-if="id.type==='spot_grid'">
      <text class="block receipt-amount">{{facts.asset}}/USDT · {{facts.grids}} 格</text>
      <text class="small block">区间 {{facts.lower}} – {{facts.upper}} USDT</text>
      <text class="small block">每格卖出 {{facts.amount}} {{facts.asset}} · 最多 {{facts.rounds}} 轮</text>
      <text class="small block">已配对 {{facts.completed}} 轮 · 当前挂单 {{facts.open}} 笔</text>
      <button class="text-btn" @click="livePage('grid',{order:id.id})">查看网格明细 ›</button>
    </template>
    <template v-else-if="id.type==='disconnect'">
      <text class="block strong">{{facts.seconds}} 秒保护 · 已撤 {{facts.cancelled}} / {{facts.amount}} 笔</text>
      <text v-for="o in facts.orders" :key="o.id" class="small block">{{walletName(o.wallet)}} · {{o.symbol}} #{{o.id.slice(0,8)}} · {{o.result.applied?'已解冻 '+o.result.released+' '+o.asset:'未由保护撤销'}}</text>
      <button class="text-btn dg-lookup" @click="livePage('disconnect',{order:id.id})">核对断线保护 ›</button>
    </template>
    <template v-else-if="id.type==='twap'">
      <text class="block receipt-amount">{{facts.asset}}/USDT · {{walletName(facts.wallet)}}</text>
      <text class="small block">{{facts.intent==='close'?'只减仓 · ':''}}{{facts.side==='buy'?'买入':'卖出'}}限价 {{facts.price}} USDT</text>
      <text class="small block">已执行 {{facts.done}} / {{facts.parts}} 期 · 已成交 {{facts.filled}} / {{facts.amount}} {{facts.asset}}</text>
      <text class="small block">成交均价 {{facts.average || '—'}} USDT</text>
      <button class="text-btn" @click="livePage('twap',{order:id.id})">查看执行明细 ›</button>
    </template>
    <template v-else-if="id.type==='trade_cooling'">
      <text class="block receipt-amount">暂停 {{facts.amount}} 天</text>
      <text class="small block">北京起始 {{beijing(facts.startedMs)}}</text>
      <text class="small block">北京结束 {{beijing(facts.untilMs)}}</text>
      <text v-if="facts.state==='futures'" class="small block">撤回开仓委托 {{facts.orders}} 笔 · 条件开仓 {{facts.conditions}} 笔</text>
      <text class="small muted block">生效后不能提前解除</text>
    </template>
    <template v-else-if="id.type==='futures_income'">
      <text class="block receipt-amount">{{facts.state==='income'?'+':''}}{{facts.amount}} {{facts.asset}}</text>
      <text class="small block">{{facts.reason}}</text>
      <text class="tiny muted block" selectable>流水关联号 {{facts.ref}}</text>
    </template>
    <template v-else-if="id.type==='convert_small'">
      <text class="block receipt-amount">现货到账 {{ facts.amount }} {{ facts.asset }}</text>
      <text class="small block">{{ walletName(facts.payWallet) }} · 服务费 {{ facts.fee }} {{ facts.asset }}</text>
      <view v-for="l in facts.items" :key="l.fill" class="small">
        <text class="block">{{l.pay}} {{l.asset}} → {{l.receive}} {{facts.asset}}</text>
        <text class="tiny muted block" selectable>成交 {{l.fill}}</text>
      </view>
    </template>
    <template v-else-if="id.type==='position_reduce'">
      <text class="block receipt-amount">{{facts.amount}} {{facts.symbol}} · {{facts.positions}} 笔仓位</text>
      <text class="small block">{{facts.count}} 笔成交 · 均价 {{facts.average}} USDT</text>
      <text class="small block">实现盈亏 {{facts.pnl}} · 释放保证金 {{facts.margin}} USDT</text>
      <text class="small block">手续费 {{facts.fee}} USDT<text v-if="facts.bnbFee!=='0'"> + {{facts.bnbFee}} BNB</text></text>
      <button class="text-btn reduce-lookup" @click="livePage('reduce',{order:id.id})">查看减仓回执 ›</button>
    </template>
    <template v-else-if="id.type==='position_reverse'">
      <text class="block receipt-amount">{{facts.amount}} {{facts.symbol}} · 新仓 {{facts.leverage}}×</text>
      <text class="small block">平仓均价 {{facts.closeAverage}} · 已实现盈亏 {{facts.pnl}} USDT</text>
      <text class="small block">开仓均价 {{facts.openAverage}} · 保证金 {{facts.margin}} USDT</text>
      <text class="tiny muted block" selectable>平仓委托 {{facts.closeOrder}}</text>
      <text class="tiny muted block" selectable>反向委托 {{facts.openOrder}}</text>
    </template>
    <template v-else-if="id.type==='invite'">
      <text class="block receipt-amount">{{facts.direction==='friend'?'好友返费':'邀请返佣'}} {{facts.amount}} {{facts.asset}}</text>
      <text class="block small">{{inviteMarkets[facts.market]}} · 我的比例 {{facts.pct}}% · 资金账户{{facts.movement?' #'+facts.movement:''}}</text>
      <button class="text-btn small" @click="livePage('invite',{order:id.id})">查看我的凭证 ›</button>
    </template>
    <template v-else-if="id.type==='vip'">
      <text class="block receipt-amount">VIP {{facts.level}} · 返费 {{facts.amount}} {{facts.asset}}</text>
      <text class="block small">{{facts.symbol}}/USDT · {{walletName(facts.wallet)}} · 成交 #{{facts.fill}}</text>
      <text class="block small">净手续费 {{facts.basis}} {{facts.asset}} · 返费比例 {{facts.percent}}%</text>
      <text v-if="facts.movement" class="block small">资金账户流水 #{{facts.movement}}</text>
    </template>
    <template v-else-if="id.type==='exit_ladder'">
      <text class="block receipt-amount">{{facts.asset}}/USDT · {{facts.side==='long'?'平多':'平空'}} {{facts.amount}} {{facts.asset}}</text>
      <view v-for="(l,i) in facts.levels" :key="l.tier" class="small">
        <text class="block strong">第 {{l.tier}} 档 · {{l.quantity}} {{facts.asset}}</text>
        <text class="block muted">止盈 {{l.takeProfit||'—'}} · 止损 {{l.stopLoss||'—'}}</text>
        <text class="block muted">成交 {{facts.activity[i].filled}} · 挂单 {{facts.activity[i].resting}} · {{facts.activity[i].pending}} 笔待触发</text>
      </view>
      <button class="text-btn" @click="livePage('exitLadder',{section:'group',symbol:facts.asset,order:id.id})">查看整组分档记录 ›</button>
    </template>
    <template v-else-if="id.type==='funding_cover'">
      <text class="strong block">{{facts.symbol}} 永续 · {{facts.source==='spot'?'现货':'资金'}}账户</text>
      <text class="small block">结算 {{beijing(facts.endsMs)}} · 北京时间</text>
      <text class="small block">授权上限 {{facts.cap}} · 实际补足 {{facts.amount}} USDT</text>
      <button class="text-btn cover-lookup" @click="livePage('fundingCover',{symbol:facts.symbol,order:id.id})">查看补足回执 ›</button>
    </template>
    <template v-else-if="id.type==='margin_limit'">
      <text class="block receipt-amount">{{facts.symbol}}/USDT · {{facts.previous}}× → {{facts.factor}}×</text>
      <text class="small block">逐仓借款与带债划出 · 设置版本 #{{facts.revision}}</text>
    </template>
    <template v-else-if="id.type==='margin_interest'">
      <text class="block strong">{{facts.symbol}} 逐仓 · {{facts.asset}}</text>
      <text class="small block">{{facts.state==='opening'?'期初欠息 '+facts.opening:'上笔欠息 '+facts.before+' · 新增 '+facts.accrued}}</text>
      <text class="small block">本笔付息 {{facts.paid}} · 剩余欠息 {{facts.after}}</text>
      <button class="text-btn interest-lookup" @click="livePage('marginInterest',{symbol:facts.symbol,asset:facts.asset,order:id.id})">核对利息账单 ›</button>
    </template>
    <template v-else-if="id.type==='wallet_repay'">
      <text class="block receipt-amount">共 {{facts.amount}} 笔 · 还清 {{facts.cleared}} 笔</text>
      <view v-for="p in facts.items" :key="p.repayment">
       <text class="small block strong">{{p.symbol}} 逐仓 · {{p.paid}} {{p.asset}}</text>
       <text class="small muted block">本金 {{p.principal}} · 利息 {{p.interest}} · 流水 #{{p.movement}}</text>
      </view>
      <button class="text-btn" @click="livePage('walletRepay',{order:id.id})">查看多账户还款回执 ›</button>
    </template>
    <template v-else-if="id.type==='margin_exit'">
      <text class="block receipt-amount">{{facts.symbol}} / USDT · {{facts.settle?'结算为 '+facts.settle:'还清本息'}}</text>
      <text v-if="facts.trade" class="small block">{{facts.trade.side==='buy'?'买入':'卖出'}} {{facts.trade.quantity}} {{facts.symbol}} · {{facts.trade.cash}} USDT</text>
      <view v-for="l in facts.legs" :key="l.asset" class="small">
        <text class="block">{{l.asset}} 还款 {{l.paid}} · 利息 {{l.interest}}</text>
        <text v-if="l.credit" class="block">转回现货 {{l.transferred}} {{l.asset}} · #{{l.credit}}</text>
      </view>
    </template>
    <template v-else-if="id.type==='position_guard'">
      <text class="block receipt-amount">{{facts.symbol}}/USDT · {{facts.side==='long'?'多仓':'空仓'}} · {{facts.amount==='0'?'未追加':'追加 '+facts.amount+' USDT'}}</text>
      <text class="block small">标记价 {{facts.mark}} · 触发时权益 {{facts.equity}} USDT</text>
      <text class="block small">保证金 {{facts.marginBefore}} → {{facts.marginAfter}} USDT</text>
      <text class="block small">本方强平价 {{facts.triggerBefore || '—'}} → {{facts.triggerAfter || '—'}}</text>
      <text class="block small" selectable>仓位 {{facts.contract}}</text>
      <text v-if="facts.movement" class="block small">合约资金流水 #{{facts.movement}}</text>
    </template>
    <template v-else-if="id.type==='position_leverage'">
      <text class="block receipt-amount">{{facts.symbol}} · {{facts.side==='long'?'多仓':'空仓'}}　{{facts.previous}}× → {{facts.target}}×</text>
      <text class="block small">保证金 {{facts.marginBefore}} → {{facts.marginAfter}} USDT</text>
      <text class="block small">本方强平触发价 {{facts.triggerBefore || '—'}} → {{facts.triggerAfter || '—'}}</text>
      <text class="block small" selectable>仓位 {{facts.contract}}</text>
    </template>
    <text v-else class="block receipt-amount">{{ id.type==='margin_call'?'标记价 ':'' }}{{ facts.amount }} {{ facts.asset }}</text>
    <view v-if="id.type==='earn'" class="small">
      <text class="block">年化奖励率 {{ (facts.bps/100).toFixed(2) }}% · {{walletName(facts.account)}}</text>
      <text class="block">结算至 {{when(facts.through)}}</text>
      <text v-if="facts.roll" class="block strong">{{rollReasons[facts.roll.reason]}} · 复投 {{facts.roll.amount}} {{facts.asset}} · 留在现货 {{facts.roll.spot}} {{facts.asset}}</text>
      <text v-if="facts.rewardCredit" class="block">{{facts.roll?'奖励合计':'现货奖励'}} {{facts.reward}} {{facts.asset}} · #{{facts.rewardCredit}}</text>
      <text v-if="facts.credit" class="block">本金流水 #{{facts.debit}} → #{{facts.credit}}</text>
      <text class="block" selectable>产品编号 {{facts.product}}</text>
    </view>
    <view v-if="id.type==='wallet_pay'" class="small">
      <template v-if="facts.refund">
        <text class="block strong">{{facts.state==='sent'?'原单退款':'退款到账'}} · 本笔后累计已退 {{facts.refund.cumulative}} / {{facts.refund.total}} {{facts.asset}}</text>
        <text class="block" selectable>原单号 {{facts.refund.original}}</text>
        <button class="text-btn" @click="livePage('pay',{order:facts.refund.original})">查看原收付回执 ›</button>
      </template>
      <text class="block" selectable>付款 UID {{facts.sender}}</text>
      <text class="block" selectable>收款 UID {{facts.recipient}}</text>
      <text class="block">我的资金流水 #{{facts.movement}} · 手续费 {{facts.fee || '0'}} {{facts.asset}}</text>
    </view>
    <view v-if="id.type==='launchpool'" class="small">
      <text class="block">奖励币种 {{facts.rewardAsset}} · 活动 {{facts.pool.slice(-8)}}</text>
      <text v-if="facts.state==='settle'" class="block">已解锁 {{facts.unlocked}} XLAN · 现货奖励 {{facts.amount}} {{facts.asset}}</text>
      <text v-if="facts.lockMove" class="block">资金流水 #{{facts.lockMove}}</text>
      <text v-if="facts.credit" class="block">现货流水 #{{facts.credit}}</text>
      <button class="text-btn launch-lookup" @click="livePage('launch',{order:id.id})">查看奖励池记录 ›</button>
    </view>
    <view v-if="id.type==='xlan_drop'" class="small">
      <text class="block">本期预算 {{facts.budget}} {{facts.asset}} · 个人上限 {{facts.cap}} XLAN</text>
      <text class="block">统计时段 {{when(facts.startMs/1000)}} 至 {{when(facts.endMs/1000)}}</text>
      <text class="block" selectable>活动 {{facts.campaign}}</text>
      <text class="block">{{facts.credit?'现货账户流水 #'+facts.credit:'分配不足最小单位，未入账'}}</text>
    </view>
    <view v-if="id.type==='xlan'" class="small">
      <text class="block">{{facts.symbol}}/USDT · {{walletName(facts.wallet)}} · 成交 #{{facts.fill}}</text>
      <text class="block">原币扣费 {{facts.paid}} {{facts.feeAsset}}</text>
      <text v-if="facts.rulesRevision" class="block">抵扣规则 #{{facts.rulesRevision}}{{facts.limitedBy?' · '+xlanLimits[facts.limitedBy]:''}}</text>
      <text v-if="facts.state==='spent'" class="block">返还到资金账户 {{facts.refund}} {{facts.feeAsset}}</text>
      <text class="block" selectable>委托编号 {{facts.order}}</text>
    </view>
    <view v-if="id.type==='perp_condition'" class="small">
      <text class="block">{{facts.side==='buy'?'条件开多':'条件开空'}} · {{sourceName(facts.workingType)}}{{directionText(facts.direction)}} {{facts.triggerPrice}} USDT</text>
      <text v-if="facts.observation" class="block">触发行情 {{facts.observation[facts.workingType].price}} USDT</text>
      <text v-if="facts.child" class="block" selectable>子单 {{facts.child.id}} · 成交 {{facts.child.filled}} {{facts.asset}}</text>
      <text v-if="facts.reason" class="block">{{facts.reason}}</text>
    </view>
    <view v-if="id.type==='margin_call' && facts.marginCall" class="small">
      <text class="block">{{ facts.marginCall.symbol }}/USDT · 触线时资产负债比 {{ facts.marginCall.ratio }}×</text>
      <text class="block">预警线 {{ (facts.marginCall.thresholdPercent/100).toFixed(2) }}× · 当时负债折合 {{ facts.marginCall.debtValue }} USDT</text>
    </view>
    <view v-if="id.type==='margin_topup'  && facts.topUp" class="small">
      <text class="block">{{ facts.topUp.symbol }}/USDT · 现货划入 {{facts.topUp.quotePaid}} USDT 和 {{facts.topUp.basePaid}} {{facts.topUp.symbol}}</text>
      <text class="block">资产负债比 {{facts.topUp.beforeRatio}}× → {{facts.topUp.afterRatio}}× · 标记价 {{facts.topUp.markPrice}} USDT</text>
      <text class="block">授权版本 {{facts.topUp.policyRevision}}</text>
    </view>
    <view v-if="id.type==='convert'" class="small">
      <text class="block">支付 {{ facts.paidAmount }} {{ facts.paidAsset }} · {{ walletName(facts.payWallet) }}</text>
      <text class="block">到账 {{ facts.amount }} {{ facts.asset }} · {{ walletName(facts.receiveWallet) }}</text>
    </view>
    <template v-if="id.type==='liquidation'">
      <text class="small block">标记价 {{ facts.mark }} · 结算价 {{ facts.exit }} USDT</text>
      <text class="small block">结算盈亏 {{ facts.realized }} USDT · 基金到账 {{ facts.myCredit }} USDT</text>
      <text v-if="facts.adlRole" class="small block">{{ adlRoles[facts.adlRole] }} · 自动减仓抵减 {{ facts.adlAbsorbed }} USDT</text>
      <text v-if="facts.uncovered!=='0'" class="small block">未覆盖差额 {{ facts.uncovered }} USDT</text>
    </template>
    <text v-if="facts.from" class="small block"
      >{{ walletName(facts.from) }} → {{ walletName(facts.to) }}</text
    >
    <text v-if="facts.wallet && id.type==='order'" class="small block"
      >{{ walletName(facts.wallet) }} · {{ facts.side === 'buy' ? '买入' : '卖出' }} ·
      {{ facts.orderType === 'market' ? '保护价' : '委托价' }} {{ facts.price }} USDT</text
    >
    <text v-if="facts.filled != null" class="small block"
      >成交 {{ facts.filled }} · 余量 {{ facts.remaining }} · 保护到期 {{ facts.prevented }}
      {{ facts.asset }}</text
    >
    <text v-if="facts.goodTillDate" class="small block">GTD 至 {{ deadlineLabel(facts.goodTillDate) }}</text>
    <text v-if="facts.priceMatch" class="small block">{{ priceMatchLabel(facts.priceMatch) }}</text>
    <text v-if="facts.expiry" class="small block">定时到期 {{ facts.expiry.quantity }} {{ facts.asset }} · {{ expiryRelease(facts) }}</text>
    <text v-if="facts.commission" class="small block">成交手续费 {{paidFeeText(facts.commission)}}<template v-if="facts.commission.waived!=='0'"> · 减免 {{facts.commission.waived}} {{facts.commission.waivedAsset || facts.commission.asset}}</template></text>
    <template v-if="id.type==='order' && facts.feeCosts">
      <text v-for="([label,value],index) in costProof(facts.feeCosts)" :key="index" class="small block fee-support">{{label}} {{value}}</text>
      <button class="text-btn small" @click="livePage('feeCosts',{order:id.id})">本单手续费账单 ›</button>
    </template>
    <view v-if="facts.iceberg" class="small block">
      <text>冰山委托 · 第 {{facts.iceberg.part}}/{{facts.iceberg.parts}} 段 · 每段 {{facts.iceberg.icebergQty}} {{facts.asset}}</text>
      <text v-if="facts.state==='open'" class="block">展示 {{facts.iceberg.visibleQty}} · 隐藏 {{facts.iceberg.hiddenQty}}</text>
    </view>
    <PricingSnapshot v-if="facts.spotPeg" :quote="facts.spotPeg"/>
    <view v-if="facts.drawingOrigin" class="list-row"><text>原始画线取价</text>
      <text>{{ priceOriginLabel(facts.drawingOrigin) }} · {{ facts.drawingOrigin.price }} USDT</text></view>
    <BalanceProof v-if="facts.balanceSizing" :item="facts.balanceSizing" :closing="facts.venue==='perp' && facts.balanceSizing.asset!=='USDT'"/>
    <QuoteMarketInfo v-if="facts.quoteOrder" :item="facts.quoteOrder" :symbol="facts.asset" :side="facts.side"/>
    <view v-if="facts.marginCondition" class="small block">
      <text class="block">条件组设单借入 {{ facts.marginCondition.borrowed }} {{ facts.marginCondition.asset }} · 本委托初始占用借款 {{ facts.marginCondition.legBorrowReserveAtPlacement }} {{ facts.marginCondition.asset }}</text>
      <text class="tiny muted block identifier" selectable>条件单 {{ facts.marginCondition.id }}</text>
    </view>
    <CloseSettlement v-if="facts.closeSettlement" :order="id.id" :info="facts.closeSettlement" :symbol="facts.asset" total />
    <text v-if="facts.fee != null && !['position_reduce','wallet_pay','convert_small'].includes(id.type)" class="small block">手续费 {{ facts.fee }} {{ facts.asset }}</text>
    <text v-if="id.network || facts.network" class="small block"
      >{{ id.network || facts.network
      }}<template v-if="id.index != null">
        · {{ id.index === -1 ? '原生币直接转入' : '记录序号 ' + id.index }}</template
      ><template v-if="facts.height != null">
        · {{ (id.network === 'SOL' ? '槽位 ' : '区块 ') + facts.height }}</template
      ></text
    >
    <text v-if="facts.native" class="small block"
      >链上转入 {{ facts.native }} {{ facts.asset }}<template v-if="facts.remainder && facts.remainder!=='0'"> · 累计尾数 {{ facts.remainder }}</template></text
    >
    <text v-if="facts.carried && facts.carried!=='0'" class="small block">历史尾数结转 {{ facts.carried }} {{ facts.asset }}</text>
    <text v-if="facts.blockHash" class="tiny muted block identifier" selectable>区块哈希 {{ facts.blockHash }}</text>
    <text v-if="facts.solidStatus" class="tiny block" :class="facts.solidStatus==='review'?'warning-text':'muted'">{{solidStatusLabel[facts.solidStatus]}}</text>
    <text class="small muted block">{{ when(facts.created) }}</text>
    <text class="tiny muted block identifier" selectable
      >{{ id.type === 'deposit' ? '交易哈希' : '业务编号' }} {{ id.id }}</text
    >
    <text v-if="facts.chainReview" class="small warning-text block">链上记录正在复核，相关资金受限。</text>
    <text v-if="facts.txHash" class="tiny muted block identifier" selectable
      >交易哈希 {{ facts.txHash }}</text
    >
    <text v-if="!card.current" class="small muted block">当前账本已归档该记录，显示咨询时保存的凭证。</text>
    <template v-if="card.initial && card.current && card.recordedAt">
      <button class="text-btn" @click="expanded = !expanded">
        {{ expanded ? '收起咨询时凭证' : '查看咨询时凭证' }}
      </button>
      <view v-if="expanded" class="small muted original">
        <text class="block"
          >{{ when(Math.floor(card.recordedAt / 1000)) }} · {{ status(card.initial) }} ·
          {{ id.type==='margin_limit'?card.initial.symbol+'/USDT · '+card.initial.previous+'× → '+card.initial.factor+'×':card.initial.amount+' '+card.initial.asset }}</text
        >
        <text v-if="card.initial.filled != null" class="block"
          >当时成交 {{ card.initial.filled }} · 余量 {{ card.initial.remaining }} · 保护到期
          {{ card.initial.prevented }}</text
        >
        <text v-if="card.initial.commission" class="block">咨询时累计手续费 {{ paidFeeText(card.initial.commission) }}<template v-if="card.initial.commission.waived !== '0'"> · 减免 {{ card.initial.commission.waived }} {{ card.initial.commission.waivedAsset || card.initial.commission.asset }}</template></text>
        <text v-for="([label,value],index) in costProof(card.initial.feeCosts)" :key="index" class="block">咨询时{{label}} {{value}}</text>
        <CloseSettlement v-if="card.initial.closeSettlement" :order="id.id" :info="card.initial.closeSettlement" :symbol="card.initial.asset" total />
        <text v-if="card.initial.txHash" class="block identifier" selectable>{{ card.initial.txHash }}</text>
      </view>
    </template>
  </view>
</template>
<script setup>
import DepositCheck from './DepositCheck.vue'
import Decimal from 'decimal.js'
import {rollReasons} from '../../../shared/security/earn-reinvest.js'
import {feeCostModel} from '../../../shared/security/fee-costs.js'
import {limits as xlanLimits} from '../../utils/xlanRules.js'
import {inviteMarkets} from '../../utils/invite.js'
import {summary,sources,executionStates} from '../../utils/pnlTarget.js'
import {reserveLabels} from '../../utils/portfolio.js'
import {beijing} from '../../utils/tradeCooling.js'
import {solidStatusLabel} from '../../utils/depositReceipts.js'
import {paidFeeText} from '../../utils/tradeFees.js'
import QuoteMarketInfo from './QuoteMarketInfo.vue'
import { priceOriginLabel } from '../../utils/orderTicket.js'
import BalanceProof from './BalanceProof.vue'
import {sourceName,directionText} from '../../utils/perpConditions.js'
import {partialOrderLabel} from '../../../shared/security/exit-review.js'
import CloseSettlement from './CloseSettlement.vue'
import PricingSnapshot from '../chart/PricingSnapshot.vue'
import { priceMatchLabel } from '../../utils/priceMatch.js'
import { adlRoles } from '../../utils/liquidations.js'
import { deadlineLabel, expiryRelease } from '../../utils/orderTicket.js'
import { computed, ref } from 'vue'
import { livePage, walletName, when } from '../../services/platform.js'
import { supportState } from '../../services/supportLabels.js'
import { receiptNames } from '../../utils/support.js'
const {proof:costProof}=feeCostModel(Decimal.clone({precision:80,toExpPos:90}))
const p = defineProps({ card: { type: Object, required: true } })
const id = computed(() => p.card.key),
  facts = computed(() => p.card.current || p.card.initial),
  expanded = ref(false)
const status = (f) => id.value.type==='order' && partialOrderLabel(f) ? partialOrderLabel(f) : id.value.type==='wallet_pay' && f.refund
  ? (f.state==='sent'?'已退款':'退款到账') : supportState(id.value.type, f.state)
</script>
<style scoped>
.support-receipt {
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 8px;
  background: white;
  overflow-wrap: anywhere;
}
.receipt-amount {
  font-size: 17px;
  font-weight: 650;
  margin: 4px 0;
}
.identifier {
  word-break: break-all;
}
.original {
  padding-top: 4px;
}
</style>
