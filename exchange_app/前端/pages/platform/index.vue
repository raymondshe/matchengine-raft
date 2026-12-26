<template>
  <PageFrame :title="titles[screen] || '交易账户'" :active="active" wide>
    <text v-if="syncError" class="warning-text block">{{ syncError }}</text>
    <AccountView v-if="screen === 'account'" />
    <view v-else-if="screen === 'practice'" class="panel pad">
      <text class="h3">本机练习账户</text>
      <text class="screen-note block section-gap">
        可在这里练习申购、赎回或发布广场笔记。练习资产与平台资产分别记账。
      </text>
      <button class="btn primary section-gap" @click="changeMode(false)">进入练习账户</button>
    </view>
    <view v-else-if="screen === 'services'" class="service-grid">
      <button v-for="s in services" :key="s[0]" class="panel pad row gap12" @click="open(s[0])">
        <Icon :name="s[2]" />
        <text>{{ s[1] }}</text>
      </button>
    </view>
    <P2pView v-else-if="screen === 'p2p'" :key="mode+orderFilter" :reference="orderFilter" :initial="mode" :data="profile" />
    <RiskClearingDetail v-else-if="screen==='riskClearing'" :key="symbol+orderFilter" :symbol="symbol" :id="orderFilter"/>
    <AuthBox v-else-if="!token" :key="invitation" :initial="invitation?'register':'login'" :initial-invite="invitation" />
    <view v-else-if="!profile" class="panel pad">
      正在同步账户
      <button class="text-btn" @click="refresh">重试</button>
    </view>
    <template v-else>
      <view v-if="profile.user.frozen" class="summary-box section-gap">
        <text>{{ profile.depositRestrictions?.length ? '链上区块正在复核，账户资金已冻结' : '账户资金已冻结' }}</text>
        <button class="text-btn" @click="contact()">联系客服</button>
      </view>
      <WalletView
        v-if="screen === 'funds'"
        :data="profile"
        :key="profile.user.id + mode + fromWallet + to + walletAsset + orderFilter + section"
        :initial="mode"
        :withdrawal-id="mode==='withdraw'?orderFilter:''"
        :payment-id="mode==='transfer'&&section!=='vip'&&section!=='small'&&section!=='invite'?orderFilter:''"
        :small-id="mode==='transfer'&&section==='small'?orderFilter:''"
        :invite-id="mode==='transfer'&&section==='invite'?orderFilter:''"
        :vip-id="mode==='transfer'&&section==='vip'?orderFilter:''"
        :to-wallet="to" :from-wallet="fromWallet" :initial-asset="walletAsset"
      />
      <WithdrawalAddressBook v-else-if="screen === 'withdrawalBook'" :owner="profile.user.id" />
      <EarnView v-else-if="screen==='earn'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :reference="orderFilter" />
      <LaunchPool v-else-if="screen==='launch'" :key="profile.user.id+orderFilter+section" :owner="profile.user.id" :reference="orderFilter" :initial="section" />
      <XlanDrops v-else-if="screen==='drops'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :reference="orderFilter" />
      <InviteView v-else-if="screen==='invite'" :key="profile.user.id+orderFilter+invitation" :owner="profile.user.id" :reference="orderFilter" :incoming="invitation" />
      <VipView v-else-if="screen==='vip'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :reference="orderFilter" />
      <FeeCosts v-else-if="screen==='feeCosts'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :order="orderFilter" />
      <XlanView v-else-if="screen==='xlan'" :key="profile.user.id+orderFilter" :reference="orderFilter" />
      <TransferBatch v-else-if="screen==='transferBatch'" :key="profile.user.id+orderFilter+fromWallet+to+walletAsset"
        :owner="profile.user.id" :reference="orderFilter" :from="fromWallet" :to="to" :asset="walletAsset" />
      <WalletPay v-else-if="screen==='pay'" :key="profile.user.id+orderFilter+mode" :owner="profile.user.id" :initial="mode" :reference="orderFilter" />
      <BnbFees v-else-if="screen==='bnbFees'" :key="profile.user.id" />
      <OutboundGuard v-else-if="screen==='outbound'" :key="profile.user.id+walletAsset+orderFilter" :owner="profile.user.id" :initial="walletAsset" :reference="orderFilter" />
      <DeviceSecurity v-else-if="screen === 'security'" :data="profile" />
      <SmallExchange v-else-if="screen==='small'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :reference="orderFilter" />
      <ExposureView v-else-if="screen==='exposure'" :key="profile.user.id+symbol" :owner="profile.user.id" :initial="symbol" />
      <SpotBasis v-else-if="screen==='spotBasis'" :key="profile.user.id+walletAsset" :owner="profile.user.id" :initial="walletAsset"/>
      <BalanceDays v-else-if="screen==='balanceDays'" :key="profile.user.id + mode + walletAsset" :owner="profile.user.id" :account="mode" :asset="walletAsset"/>
      <PortfolioView v-else-if="screen==='portfolio'" :key="profile.user.id + mode + walletAsset + section" :owner="profile.user.id" :initial-wallet="mode" :initial-asset="walletAsset" :section="section" />
      <ConvertView v-else-if="screen==='convert'" :key="profile.user.id + mode + orderFilter" :initial-fill="mode==='plan'?'':orderFilter" :initial-plan="mode==='plan'?orderFilter:''" :data="profile" :for-funding="mode==='fundingUsdt'" />
      <view v-else-if="screen==='marginCalls'" class="panel pad"><MarginCallInbox :initial-symbol="symbol" /></view>
      <PositionGuard v-else-if="screen==='guard'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :contract="orderFilter" />
      <AlertReview v-else-if="screen==='guardChart'" :key="profile.user.id+orderFilter" :seq="orderFilter" guard />
      <AlertReview v-else-if="screen==='marginCallChart'" :seq="orderFilter" margin-call />
      <SpotGrid v-else-if="screen==='grid'" :key="profile.user.id+orderFilter+section+symbol" :owner="profile.user.id" :reference="orderFilter" :section="section" :symbol="symbol" />
      <ScaledOrders v-else-if="screen==='scaled'" :key="profile.user.id+mode+orderFilter+section+symbol+source" :owner="profile.user.id" :initial="mode" :reference="orderFilter" :section="section" :symbol="symbol" :side="source" />
      <DisconnectView v-else-if="screen==='disconnect'" :key="profile.user.id+mode+symbol+orderFilter+section" :owner="profile.user.id" :initial="mode" :symbol="symbol" :reference="orderFilter" :section="section"/>
      <TwapView v-else-if="screen==='twap'" :key="profile.user.id+mode+orderFilter+section+symbol" :owner="profile.user.id" :initial="mode" :reference="orderFilter" :section="section" :symbol="symbol" :side="source" />
      <TradingCooling v-else-if="screen==='cooling'" :key="profile.user.id+mode" :owner="profile.user.id" :initial="mode" />
      <PnlTarget v-else-if="screen==='pnlTarget'" :key="profile.user.id+orderFilter" :owner="profile.user.id" :reference="orderFilter" />
      <FuturesPnl v-else-if="screen==='pnl'" :key="profile.user.id+walletAsset" :owner="profile.user.id" :asset="walletAsset" />
      <LeverageBatch v-else-if="screen==='leverageBatch'" :key="profile.user.id+symbol+mode+orderFilter" :owner="profile.user.id" :initial-symbol="symbol" :initial-mode="mode" :reference="orderFilter"/>
      <PositionReduce v-else-if="screen==='reduce'" :key="profile.user.id+symbol+mode+orderFilter" :owner="profile.user.id" :initial-symbol="symbol" :initial-side="mode" :reference="orderFilter" />
      <ExitLadder v-else-if="screen==='exitLadder'" :key="profile.user.id+orderFilter+symbol+section" :owner="profile.user.id" :symbol="symbol" :contract="section==='group'?'':orderFilter" :group="section==='group'?orderFilter:''"/>
      <PositionReverse v-else-if="screen==='reverse'" :key="profile.user.id+orderFilter+section" :owner="profile.user.id" :contract="section==='new'?orderFilter:''" :reference="section==='new'?'':orderFilter" />
      <FundingCover v-else-if="screen==='fundingCover'" :key="profile.user.id+symbol+orderFilter+section" :owner="profile.user.id" :initial-symbol="symbol" :reference="orderFilter" :initial="section" />
      <InterestDays v-else-if="screen==='interestDays'" :key="profile.user.id+symbol+walletAsset" :owner="profile.user.id" :initial-symbol="symbol" :initial-asset="walletAsset" />
      <MarginInterest v-else-if="screen==='marginInterest'" :key="profile.user.id+symbol+orderFilter+walletAsset" :owner="profile.user.id" :initial-symbol="symbol" :initial-asset="walletAsset" :reference="orderFilter" />
      <WalletRepay v-else-if="screen==='walletRepay'" :key="profile.user.id+symbol+section+orderFilter+walletAsset" :owner="profile.user.id" :initial-symbol="symbol" :initial-asset="['debt','interest'].includes(section)?walletAsset:''" :initial="section" :reference="orderFilter" />
      <MarginExit v-else-if="screen==='marginExit'" :key="profile.user.id+symbol+orderFilter+section" :owner="profile.user.id" :initial-symbol="symbol" :initial="section" :reference="orderFilter" />
      <MarginView v-else-if="screen === 'margin'" :data="profile" :initial-symbol="symbol" />
      <AlertCenter v-else-if="screen==='alerts'" :key="profile.user.id+section+source+symbol+orderFilter" :reference="orderFilter" :section="section" :source="source" :symbol="symbol" />
      <AlertReview v-else-if="screen==='alertReview'" :seq="orderFilter" />
      <ExitTriggerChart v-else-if="['exitChart','entryChart','conditionalOpenChart'].includes(screen)" :conditional="screen==='conditionalOpenChart'" :entry="screen==='entryChart'" :key="screen+profile.user.id+orderFilter" :id="orderFilter" :initial-zone="reviewZone"/>
      <ConditionReductionChart v-else-if="screen==='conditionChart' && pricingRevision" :key="orderFilter+pricingRevision" :id="orderFilter" :revision="pricingRevision"/>
      <ConditionChart v-else-if="screen === 'conditionChart'" :key="orderFilter+mode" :id="orderFilter" :initial-mode="mode" />
      <OrderChartReview v-else-if="['chartReview','fillChart','expiryChart','pricingChart'].includes(screen)"
        :key="screen+orderFilter+pricingRevision+fillSeq+reviewZone" :initial-zone="reviewZone" :id="orderFilter" :pricing="screen==='pricingChart'?pricingRevision:null" :expiry="screen==='expiryChart'" :fill="screen === 'fillChart' ? fillSeq : null" />
      <LiquidationDetail v-else-if="screen==='liquidation'" :key="orderFilter+profile.user.id" :id="orderFilter" :owner="profile.user.id"/>
      <PreventionChart v-else-if="screen==='preventionChart'" :id="orderFilter"/>
      <CancelOrders v-else-if="screen==='cancelOrders'" :key="mode+symbol+section" :wallet="mode" :symbol="symbol" :initial="section" :owner="profile.user.id" />
      <OrderHistory v-else :key="profile.user.id+section+orderFilter+mode+symbol+movement" :movement="movement" :data="profile" :initial="section" :order="orderFilter" :initial-account="mode" :initial-symbol="symbol" />
    </template>
  </PageFrame>
</template>
<script setup>
import { usePageQuery } from '../../utils/navigation.js'
import { ref, computed } from 'vue'
import { onShow, onBackPress } from '@dcloudio/uni-app'
import { walletRouteParam } from '../../utils/venueMarkets.js'
import { chartZoneFromParam } from '../../utils/chart.js'
import { provideChartBack } from '../../components/chart/navigation.js'
import PageFrame from '../../components/PageFrame.vue'
import PositionGuard from '../../components/platform/PositionGuard.vue'
import AlertCenter from '../../components/platform/AlertCenter.vue'
import AlertReview from '../../components/platform/AlertReview.vue'
import ExitTriggerChart from '../../components/platform/ExitTriggerChart.vue'
import ConditionChart from '../../components/platform/ConditionChart.vue'
import ConditionReductionChart from '../../components/platform/ConditionReductionChart.vue'
import OrderChartReview from '../../components/platform/OrderChartReview.vue'
import Icon from '../../components/Icon.vue'
import EarnView from '../../components/platform/EarnView.vue'
import LaunchPool from '../../components/platform/LaunchPool.vue'
import XlanDrops from '../../components/platform/XlanDrops.vue'
import {validCode} from '../../utils/invite.js'
import InviteView from '../../components/platform/InviteView.vue'
import VipView from '../../components/platform/VipView.vue'
import FeeCosts from '../../components/platform/FeeCosts.vue'
import XlanView from '../../components/platform/XlanView.vue'
import WalletPay from '../../components/platform/WalletPay.vue'
import BnbFees from '../../components/platform/BnbFees.vue'
import AccountView from '../../components/platform/AccountView.vue'
import AuthBox from '../../components/platform/AuthBox.vue'
import ExposureView from '../../components/platform/ExposureView.vue'
import SpotBasis from '../../components/platform/SpotBasis.vue'
import BalanceDays from '../../components/platform/BalanceDays.vue'
import PortfolioView from '../../components/platform/PortfolioView.vue'
import WalletView from '../../components/platform/WalletView.vue'
import P2pView from '../../components/platform/P2pView.vue'
import WithdrawalAddressBook from '../../components/platform/WithdrawalAddressBook.vue'
import OutboundGuard from '../../components/platform/OutboundGuard.vue'
import DeviceSecurity from '../../components/platform/DeviceSecurity.vue'
import SmallExchange from '../../components/platform/SmallExchange.vue'
import ConvertView from '../../components/platform/ConvertView.vue'
import MarginCallInbox from '../../components/platform/MarginCallInbox.vue'
import PnlTarget from '../../components/platform/PnlTarget.vue'
import ScaledOrders from '../../components/platform/ScaledOrders.vue'
import SpotGrid from '../../components/platform/SpotGrid.vue'
import DisconnectView from '../../components/platform/DisconnectView.vue'
import TwapView from '../../components/platform/TwapView.vue'
import TradingCooling from '../../components/platform/TradingCooling.vue'
import FuturesPnl from '../../components/platform/FuturesPnl.vue'
import LeverageBatch from '../../components/platform/LeverageBatch.vue'
import PositionReduce from '../../components/platform/PositionReduce.vue'
import ExitLadder from '../../components/platform/ExitLadder.vue'
import PositionReverse from '../../components/platform/PositionReverse.vue'
import FundingCover from '../../components/platform/FundingCover.vue'
import InterestDays from '../../components/platform/InterestDays.vue'
import MarginInterest from '../../components/platform/MarginInterest.vue'
import TransferBatch from '../../components/platform/TransferBatch.vue'
import WalletRepay from '../../components/platform/WalletRepay.vue'
import MarginExit from '../../components/platform/MarginExit.vue'
import MarginView from '../../components/platform/MarginView.vue'
import RiskClearingDetail from '../../components/platform/RiskClearingDetail.vue'
import LiquidationDetail from '../../components/platform/LiquidationDetail.vue'
import PreventionChart from '../../components/platform/PreventionChart.vue'
import CancelOrders from '../../components/platform/CancelOrders.vue'
import OrderHistory from '../../components/platform/OrderHistory.vue'
import {
  token,
  profile,
  refresh,
  syncError,
  contact,
  livePage,
  changeMode
} from '../../services/platform.js'
onBackPress(provideChartBack())
const invitation=ref('')
const screen = ref('account'),
  mode = ref('deposit'),
  to = ref('spot'), fromWallet=ref(''), walletAsset=ref('USDT'),
  orderFilter=ref(''), movement=ref(''), fillSeq=ref(''), pricingRevision=ref(''), source=ref(''), symbol=ref(''),
  reviewZone = ref(''),
  section = ref('orders')
const titles = {
  account: '账户中心',
  security: '账户安全',
  outbound: '转出保护',
  earn: '活期赚币',
  vip: 'VIP 等级与返费',
  invite: '邀请返佣',
  feeCosts: '手续费账单',
  xlan: '平台币权益',
  drops:'持币空投',
  launch:'XLAN 奖励池',
  pay: '站内收付',
  bnbFees: 'BNB 手续费抵扣',
  withdrawalBook: '提币地址管理',
  practice: '练习功能',
  portfolio: '资产分析',
  exposure:'合约风险总览',
  spotBasis:'现货成本与盈亏',
  balanceDays: '余额走势',
  funds: '充币与划转',
  p2p: 'C2C 交易大厅',
  margin: '杠杆交易', marginExit:'逐仓结算', walletRepay:'多账户还款', transferBatch:'批量划转', marginInterest:'逐仓利息', interestDays:'逐仓利息日账单', fundingCover:'资金费补足', leverageBatch:'批量调杠杆', reduce:'同向减仓', reverse:'合约反手',exitLadder:'分档止盈止损', pnl:'合约盈亏', pnlTarget:'盈亏全平', cooling:'交易冷静期', grid:'现货网格', scaled:'分批委托', twap:'TWAP 分时委托',
  convert: '闪兑', small: '小额兑换',
  riskClearing:'合约结算批次', liquidation:'强平凭证',
  orders: '订单与流水', cancelOrders: '批量撤单', disconnect:'断线撤单保护', preventionChart:'自成交保护 K 线',
  guard:'合约保护',guardChart:'合约风险复盘',marginCalls:'逐仓风险通知',marginCallChart:'逐仓风险复盘',alerts:'通知',alertReview:'触发 K 线',
  chartReview: '委托取价复盘',
  expiryChart: '委托到期 K 线',
  pricingChart: '盘口取价 K 线',
  fillChart: '逐笔成交 K 线',
  conditionChart: '条件委托 K 线复盘',
  exitChart: '合约条件行情复盘',
  conditionalOpenChart:'条件开仓 K 线复盘',
  entryChart:'开仓保护 K 线复盘',
  services: '全部服务'
}
const services = computed(()=>[
  ['portfolio','资产分析','wallet'],
  ['spotBasis','现货成本','wallet'],
  ['funds', profile.value?.sandbox?'联调余额':'链上充币', 'deposit'],
  ...(profile.value?.sandbox?[]:[['withdraw', '链上提币', 'withdraw']]),
  ['transfer', '账户划转', 'swap'],
  ['transferBatch','批量划转','swap'],
  ['pay', '站内收付', 'payQr'],
  ['p2p', '买币 / U 商', 'people'],
  ['convert', '闪兑', 'convert'],
  ['small', '小额兑换', 'convert'],
  ['earn', '活期赚币', 'earn'],
  ['feeCosts', '手续费账单', 'wallet'],
  ['xlan', '平台币权益', 'wallet'],
  ['vip', 'VIP 返费', 'user'],
  ['invite','邀请返佣','user'],
  ['launch','XLAN 奖励池','earn'],
  ['drops','持币空投','earn'],
  ['margin', '杠杆交易', 'layers'],
  ['marginExit','逐仓结算','layers'],
  ['walletRepay','多账户还款','wallet'],
  ['marginInterest','逐仓利息','wallet'],
  ['interestDays','逐仓利息日账单','wallet'],
  ['fundingCover','资金费补足','futures'],
  ['grid','现货网格','layers'],
  ['scaled','分批委托','orders'],
  ['twap','TWAP 分时委托','orders'],
  ['cooling','交易冷静期','shield'],
  ['disconnect','断线撤单保护','shield'],
  ['outbound','转出保护','shield'],
  ['pnl','合约盈亏','futures'],
  ['pnlTarget','盈亏全平','futures'],
  ['exposure','合约风险','futures'],
  ['leverageBatch','批量调杠杆','swap'],
  ['reduce','同向减仓','swap'],
  ['reverse','反手记录','swap'],
  ['orders', '订单与流水', 'orders'],
  ['support', '我的客服会话', 'chat'],
  ['account', '账户中心', 'user'],
  ['practice', '练习账户', 'book']
])
const active = computed(() => (['p2p', 'margin','marginExit','walletRepay','marginInterest','interestDays','convert','twap','grid','scaled','disconnect'].includes(screen.value) ? 'trade' : ['exposure','leverageBatch','reduce','reverse','pnl','pnlTarget','exitLadder','fundingCover'].includes(screen.value) ? 'futures' : 'assets'))
usePageQuery('platform/index', (o) => {
  screen.value = titles[o?.screen] ? o.screen : 'account'
  mode.value = walletRouteParam(o?.mode) || 'deposit'
  walletAsset.value = o?.asset || 'USDT'
  to.value = walletRouteParam(o?.to) || 'spot'
  fromWallet.value=walletRouteParam(o?.from)
  section.value = o?.section || 'orders'
  source.value=o?.source || ''; symbol.value=o?.symbol || ''
  invitation.value=screen.value==='invite' && validCode(o?.code) ? o.code : ''
  orderFilter.value = typeof o?.order === 'string' ? o.order : ''
  movement.value = typeof o?.movement === 'string' ? o.movement : ''
  fillSeq.value = typeof o?.fill === 'string' ? o.fill : ''
  reviewZone.value = chartZoneFromParam(o?.zone) || ''
  pricingRevision.value = typeof o?.revision === 'string' ? o.revision : ''
})
onShow(() => refresh())
function open(id) {
  if (id === 'support') contact()
  else if (['transfer','withdraw'].includes(id)) livePage('funds', { mode: id })
  else livePage(id)
}
</script>
<style scoped>
.service-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}
.service-grid button {
  text-align: left;
}
</style>
