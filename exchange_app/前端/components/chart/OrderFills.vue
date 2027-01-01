<template>
  <view class="exit-fills">
    <view v-if="orderId && detail" class="ticket-detail">
      <view v-if="detail.iceberg" class="summary-box ice-receipt">
        <view class="ice-line"><text class="strong">冰山委托</text><text>第 {{ detail.iceberg.part }} / {{ detail.iceberg.parts }} 段</text></view>
        <view class="ice-meter" aria-hidden="true"><view v-for="n in detail.iceberg.parts" :key="n" :class="{used:n<detail.iceberg.part || detail.state==='filled',current:n===detail.iceberg.part && detail.state==='open'}"/></view>
        <text>单次展示上限 {{detail.iceberg.icebergQty}} {{detail.symbol}}</text>
        <view v-if="detail.state==='open'" class="ice-line">
          <text>展示 {{detail.iceberg.visibleQty}}</text><text>隐藏 {{detail.iceberg.hiddenQty}}</text>
        </view>
        <text v-else class="muted">已结束 · 盘口无剩余展示量</text>
        <button v-if="detail.iceberg.refills?.length" class="text-btn ice-expand" @click="showRefills=!showRefills">{{showRefills?'收起':'查看'}}补量记录 · {{detail.iceberg.refills.length}} 次</button>
        <view v-if="showRefills">
          <view v-for="event in detail.iceberg.refills" :key="event.part" class="ice-event">
            <view class="ice-line"><text>第 {{event.part}} 段 · 展示 {{event.visibleQty}}</text><text>余 {{event.remaining}}</text></view>
            <text class="tiny muted">{{chartDate(event.atMs,zone,'MM-DD HH:mm:ss.SSS')}} · {{event.fill?'成交 #'+event.fill:'自成交保护 #'+event.prevention}}</text>
          </view>
        </view>
      </view>
      <view v-if="detail.orderCapacity" class="summary-box original-capacity">
        <text class="strong small block">受理时的委托名额 · 第 {{ detail.orderCapacity.revision }} 版</text>
        <text class="small muted block">{{ detail.orderCapacity.immediateClose?'即时只减仓平仓':('活动委托原已用 '+detail.orderCapacity.usedBefore.orders+' / '+detail.orderCapacity.maximum.orders+'，本次申请 '+detail.orderCapacity.additional.orders+' 个') }}</text>
      </view>
      <BalanceProof v-if="detail.balanceSizing" :item="detail.balanceSizing" :closing="detail.intent==='close'"/>
      <QuoteMarketInfo v-if="detail.quoteOrder" :item="detail.quoteOrder" :symbol="detail.symbol" :side="detail.side" :zone="zone"/>
      <button v-if="detail.scaled" class="chip order-scaled" @click="livePage('scaled',{order:detail.scaled.id})">分批委托第 {{detail.scaled.level}} 档 · 查看整批 ›</button>
      <button v-if="detail.grid" class="chip order-grid" @click="livePage('grid',{order:detail.grid.id})">网格第 {{detail.grid.cell}} 格 · 第 {{detail.grid.leg}} 笔 ›</button>
      <button v-if="detail.twap" class="chip order-twap" @click="livePage('twap',{order:detail.twap.id})">TWAP 第 {{detail.twap.first}} 期 · 查看完整计划 ›</button>
      <button v-if="detail.reduction" class="chip order-reduction" @click="livePage('reduce',{order:detail.reduction})">同向减仓回执 ›</button>
      <button v-if="detail.reversal" class="chip order-reversal" @click="livePage('reverse',{order:detail.reversal})">
        反手{{detail.intent==='close'?'平仓':'开仓'}} · 查看完整回执 ›
      </button>
      <button v-if="detail.conditionalId" class="chip" @click="livePage('orders',{section:'perpConditions',order:detail.conditionalId})">查看触发开仓的条件单</button>
      <view v-if="detail.entryExit" class="summary-box"><text class="strong small">开仓止盈止损 · {{entryState(detail.entryExit.state)}}</text>
        <button class="chip" @click="livePage('orders',{section:'entryExits',order:detail.id})">查看开仓保护</button></view>
      <view v-if="detail.followUp" class="summary-box follow-status"><text class="strong small">成交后止盈止损</text>
        <text class="small block">{{ ({waiting:'等待主单全部成交',activated:'已启用后续条件',rejected:'后续条件未启用',cancelled:'后续条件已撤销'})[detail.followUp.activation] }}</text>
        <text v-if="detail.followUp.reason" class="tiny block">{{ detail.followUp.reason }}</text>
        <button class="chip" @click="livePage('orders',{section:'orderLists',order:detail.id})">查看本组委托</button>
      </view>
      <view class="row-between"
        ><text class="strong">{{ detail.symbol }}/USDT · {{ walletName(detail.wallet) }}</text
        ><text>{{ orderStatusText(detail) }}</text></view
      >
      <view class="receipt-order-id">
        <text class="tiny muted" selectable>委托编号 {{ detail.id }}</text>
        <button class="text-btn small" @click="copyOrder">复制</button>
      </view>
      <text
        >{{ accountSide(detail.side, detail.intent, detail.venue === 'perp' ? 'futures' : 'spot') }} ·
        {{ detail.type === 'market' ? '保护市价' : orderPolicies[detail.timeInForce][0] }}</text
      >
      <text
        >{{ detail.type === 'market' ? '保护价' : '限价' }} {{ fmt(detail.price) }} USDT · 委托量
        {{ fmt(detail.quantity) }} {{ detail.symbol }}</text
      >
      <text
        >已成交 {{ fmt(detail.filled) }} · {{ detail.quoteOrder ? '未使用的估算币量' : detail.state === 'open' ? '仍在挂单' : '未成交' }}
        {{ fmt(detail.remaining) }} {{ detail.symbol }}</text
      >
      <text v-if="detail.selfTradePreventionMode && !['POST_ONLY','FOK'].includes(detail.timeInForce)">自成交保护 · {{ preventionNames[detail.selfTradePreventionMode] }}</text>
      <view v-if="page.executionSummary?.averagePrice" class="execution-summary">
        <text class="strong">成交均价 {{ page.executionSummary.averagePrice }} USDT</text>
        <text>共 {{ page.executionSummary.count }} 笔 · {{ detail.venue==='perp'?'名义成交额':'累计成交额' }} {{ page.executionSummary.quoteAmount }} USDT</text>
      </view>
      <text v-else-if="detail.filled!=='0' && page.executionSummary===null" class="small muted">累计成交金额待核对</text>
      <CloseSettlement v-if="detail.closeSettlement" :order="detail.id" :info="detail.closeSettlement" :symbol="detail.symbol" :hide-volume="detail.closeSettlement.complete && !!page.executionSummary" total />
      <view v-if="detail.commission && !detail.closeSettlement?.complete" class="fee-summary"><text>累计手续费 {{ paidFeeText(detail.commission) }}</text>
        <text v-if="detail.commission.waived!=='0'" class="small muted">平仓减免 {{ detail.commission.waived }} {{ detail.commission.waivedAsset || detail.commission.asset }}</text></view>
      <text v-if="detail.goodTillDate" class="gtd-detail">自动撤单时间 {{ deadlineLabel(detail.goodTillDate) }}</text>
      <PricingSnapshot v-if="detail.spotPeg" :quote="detail.spotPeg" :zone="zone" :order-id="orderId" :revision="detail.pegRevision"/>
      <PricingSnapshot v-if="detail.pricing" :quote="detail.pricing" :zone="zone" :order-id="orderId" :revision="detail.revision"/>
      <PricingSnapshot v-if="detail.initialPricing" heading="初次委托取价" :quote="detail.initialPricing" :zone="zone" :order-id="orderId" revision="0"/>
      <template v-if="detail.expiry">
        <text>实际到期处理 {{ deadlineLabel(detail.expiry.atMs) }}</text>
        <text>到期余量 {{ detail.expiry.quantity }} {{ detail.symbol }} · {{ expiryRelease(detail) }}</text>
        <button class="chip gtd-replay" @click="livePage('expiryChart', { order: detail.id, zone: chartZoneParam(zone) })">回看委托到期 K 线</button>
      </template>
      <text v-if="detail.preventedQuantity && detail.preventedQuantity!=='0'">保护到期 {{ fmt(detail.preventedQuantity) }} {{ detail.symbol }}</text>
      <button v-if="detail.hasPrevention" class="text-btn show-stp" @click="showProtection=!showProtection">{{ showProtection?'收起保护记录':'查看自成交保护记录' }}</button>
      <PreventedMatches v-if="showProtection && detail.hasPrevention" :key="detail.id" :order="detail.id"/>
      <text
        >本单冻结 {{ fmt(detail.reserve) }}
        {{ detail.venue === 'perp' || detail.side === 'buy' ? 'USDT' : detail.symbol }}</text
      >
      <text v-if="detail.wallet.startsWith('margin:') && detail.sideEffectType">
        {{ marginEffects[detail.sideEffectType] }}<template v-if="canBorrow(detail.sideEffectType)"> · {{ detail.autoRepayAtCancel ? '撤单退还未用借款' : '撤单保留借款' }} · 借入资金仍冻结 {{ detail.borrowReserve }} {{ detail.side==='buy'?'USDT':detail.symbol }}</template>
      </text>
      <text v-if="detail.marginCondition" class="small block" selectable>条件组 {{ detail.marginCondition.id }} · 本组设单借入 {{ detail.marginCondition.borrowed }} {{ detail.side==='buy'?'USDT':detail.symbol }} · 本组剩余本金 {{ detail.marginCondition.openPrincipal }} {{ detail.side==='buy'?'USDT':detail.symbol }}</text>
      <text v-if="detail.chartPrice" class="tiny muted"
        >初始取价 {{ priceOriginLabel(detail.chartPrice, zone) }} ·
        {{ fmt(detail.chartPrice.price) }} USDT</text
      >
      <button
        v-if="detail.chartPrice"
        class="chip replay-chart"
        @click="livePage('chartReview', { order: orderId, zone: chartZoneParam(zone) })"
      >
        回看取价 K 线
      </button>
      <button v-if="detail.commission && detail.filled!=='0'" class="text-btn fund-support order-costs" @click="livePage('feeCosts',{order:detail.id})">查看本单手续费账单 ›</button>
      <button v-if="allowSupport" class="text-btn fund-support" @click="contactReceipt({type:'order',id:detail.id})">咨询这笔委托</button>
      <button v-if="detail.state === 'open'" class="chip refresh-order" :disabled="busy" @click="read">
        刷新委托
      </button>
    </view>
    <template v-if="plan && !orderId && !amendment && page?.closeSettlement?.exitReview">
      <ExitReview :info="page.closeSettlement" :symbol="symbol" :order="page.order" />
      <button v-if="allowSupport" class="text-btn fund-support review-contact" @click="contactReceipt({type:'order',id:page.order})">咨询本单成交 ›</button>
    </template>
    <text v-if="error" class="down small block"
      >{{ error }} <button class="chip" @click="read">重试</button></text
    >
    <view v-for="r in items" :key="r.seq" class="receipt">
      <view
        ><text class="strong">{{ fmt(r.price) }} USDT</text
        ><text>{{ fmt(r.quantity) }} {{ symbol }}</text></view
      >
      <view
        ><text>成交额 {{ fmt(r.amount) }} USDT</text
        ><text>{{ r.role === 'maker' ? '挂单' : r.role === 'taker' ? '吃单' : '角色待核对' }}</text></view
      >
      <view v-if="r.commission" class="fill-fee"><text>手续费 {{ r.commission.paid }} {{ r.commission.asset }}</text>
        <text>{{feePercent(r.commission.ratePpm)}}</text></view>
      <button v-if="r.commission?.invite" class="text-btn small invite-link" @click="livePage('invite',{order:r.commission.invite.id})">{{ inviteLabel(r.commission.invite) }} ›</button>
      <button v-if="r.commission?.vip" class="text-btn small vip-link" @click="livePage('vip',{order:r.commission.vip.id})">{{ vipLabel(r.commission.vip) }} ›</button>
      <button v-if="r.commission?.xlan" class="text-btn small xlan-link" @click="livePage('xlan',{order:r.commission.xlan.id})">{{xlanLabel(r.commission)}} ›</button>
        <text v-if="r.commission?.bnbDiscount" class="tiny muted block">{{bnbFeeNote(r.commission.bnbDiscount)}}</text>
      <text class="tiny muted block execution-stamp"
        >{{ chartDate(r.atMs, zone, executionTimePattern(r)) }} {{ zoneOffsetLabel(r.atMs, zone) }} · #{{
          r.seq
        }}</text
      >
      <SpotDelivery v-if="detail?.venue==='spot' || p.plan?.venue==='spot' || p.amendment?.venue==='spot'" :order="page.order" :fill="r.seq" :zone="zone" />
      <CloseSettlement v-if="r.settlement" :info="r.settlement" />
      <button class="text-btn fill-chart" @click="livePage('fillChart', { order: page.order, fill: r.seq, zone: chartZoneParam(zone) })">
        回看成交 K 线
      </button>
    </view>
    <text v-if="busy && !items.length" class="tiny muted">正在读取成交…</text>
    <view v-if="next || trail.length" class="receipt-nav"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><text>第 {{ trail.length + 1 }} 页</text
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import {inviteLabel} from '../../utils/invite.js'
import {vipLabel} from '../../utils/vip.js'
import {xlanLabel} from '../../utils/xlan.js'
import QuoteMarketInfo from '../platform/QuoteMarketInfo.vue'
import BalanceProof from '../platform/BalanceProof.vue'
import {validQuotaReceipt} from '../../utils/orderLimits.js'
import {entryState,validEntryProtection} from '../../utils/entryExits.js'
import { computed,ref,watch } from 'vue'
import SpotDelivery from '../platform/SpotDelivery.vue'
import CloseSettlement from '../platform/CloseSettlement.vue'
import ExitReview from '../platform/ExitReview.vue'
import { validReview, validCloseTotals } from '../../utils/closeSettlement.js'
import PricingSnapshot from './PricingSnapshot.vue'
import PreventedMatches from '../platform/PreventedMatches.vue'
import {feePercent,paidFeeText,bnbFeeNote} from '../../utils/tradeFees.js'
import { preventionNames } from '../../utils/selfTrade.js'
import { profile, request, token, walletName, livePage, contactReceipt } from '../../services/platform.js'
import { orderStatusText } from '../../utils/tradeHistory.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from './navigation.js'
import { zoneOffsetLabel, chartDate, chartPreferenceKey, chartZoneParam, preferredChartZone } from '../../utils/chart.js'
import { executionTimePattern, formatTradeAmount as fmt, validOrderFill, validExecutionSummary } from '../../utils/tradeActivity.js'
import { marginEffects, canBorrow } from '../../utils/marginCredit.js'
import { orderPolicies, priceOriginLabel, validOrderRecord, deadlineLabel, expiryRelease } from '../../utils/orderTicket.js'
import { accountSide } from '../../utils/accountChart.js'
const p = defineProps({
  allowSupport:{type:Boolean,default:true},
  plan: Object,
  amendment: Object,
  orderId: String,
  zone: { type: String, default: () => preferredChartZone(uni.getStorageSync(chartPreferenceKey)) }
})
const showProtection=ref(false),showRefills=ref(false)
watch([()=>p.orderId,token],()=>{showProtection.value=false;showRefills.value=false})
const visible = useChartVisibility()
const path = computed(() => {
  if (!visible.value) return ''
  if (p.orderId) return '/orders/receipt?order=' + encodeURIComponent(p.orderId)
  if (p.amendment) return '/orders/amendments/fills?revision=' + encodeURIComponent(p.amendment.revision)
  return '/positions/exits/fills?plan=' + encodeURIComponent(p.plan.id)
})
const valid = (r) => {
  if (p.orderId)
    return (
      r.owner === profile.value?.user?.id &&
      r.order === p.orderId &&
      validOrderRecord(r.detail) && (!r.detail.entryExit || (validEntryProtection(r.detail.entryExit) && r.detail.entryExit.owner===r.owner && r.detail.entryExit.id===r.order)) &&
      (r.detail.closeSettlement==null || (validCloseTotals(r.detail.closeSettlement,r.detail.filled) && validReview(r.detail.closeSettlement,p.orderId,r.detail.symbol))) &&
      (r.detail.orderCapacity===undefined || validQuotaReceipt(r.detail.orderCapacity,r.detail.wallet,r.detail.symbol)) &&
      r.detail.id === p.orderId &&
      (r.executionSummary==null || validExecutionSummary(r.executionSummary,r.detail.filled)) &&
      r.items.every(i=>validOrderFill(i) && (!i.settlement || i.settlement.order===r.order))
    )
  const matches = p.amendment
    ? r.owner === profile.value?.user?.id && r.revision === p.amendment.revision && r.order === p.amendment.id
    : r.owner === profile.value?.user?.id && r.plan === p.plan.id && r.order === p.plan.order?.id
  if (!p.amendment && r.closeSettlement && (!validCloseTotals(r.closeSettlement,p.plan.order?.filled) ||
      !validReview(r.closeSettlement,r.order,p.plan.symbol,p.plan))) return false
  return matches && r.items.every(i=>validOrderFill(i) && (!i.settlement || i.settlement.order===r.order))
}
const { page, items, trail, next, error, busy, forward, back, read } = useExitPages(path, {
  request,
  token,
  validate: valid,
  revision: computed(() => {
    if (!p.orderId) return p.plan?.order?.filled
    const working = profile.value?.orders?.find(o => o.id === p.orderId)
    return working && [working.state, working.remaining, working.reserve, working.edit_revision, working.stp_prevented].join('/')
  })
})
const detail = computed(() => page.value?.detail)
function copyOrder() {
  if (detail.value) uni.setClipboardData({data:detail.value.id})
}
watch([page, visible], ([reply, shown], _, cleanup) => {
  const d = reply?.detail
  if (!shown || d?.timeInForce !== 'GTD' || d.state !== 'open') return
  const server = Number.isSafeInteger(reply.serverTime) ? reply.serverTime : Date.now()
  const wait = Math.max(1000, Math.min(2147483000, d.goodTillDate-server+300))
  const timer = setTimeout(read, wait)
  cleanup(() => clearTimeout(timer))
})
const symbol = computed(() => (p.amendment || p.plan || detail.value)?.symbol)
</script>
<style scoped>
.exit-fills {
  background: white;
  padding: 0 7px;
}
.ticket-detail {
  display: grid;
  gap: 5px;
  padding: 8px 0;
  font-size: 12px;
  overflow-wrap: anywhere;
}
.ticket-detail button {
  justify-self: start;
  margin: 0;
}
.ice-receipt{display:flex;flex-direction:column;gap:7px;overflow-wrap:anywhere;font-size:13px;color:#1e2632}
.ice-line,.ice-meter{display:flex;flex-wrap:wrap;gap:4px 10px;justify-content:space-between}
.ice-meter{flex-wrap:nowrap;gap:4px}
.ice-meter>view{background:#dfe3e8;height:5px;flex:1;border-radius:2px}
.ice-meter>.used{background:#89919e}
.ice-meter>.current{background:#efbc08}
.ice-event{padding:7px 0;border-top:1px solid #e1e4e9}
.ice-expand{margin:0 auto 0 0;padding:4px 0;font-size:12px}
.execution-stamp {display:block;padding:3px 0;overflow-wrap:anywhere;font-variant-numeric:tabular-nums}
.receipt-order-id {display:flex;align-items:center;gap:8px}
.receipt-order-id text {min-width:0;overflow-wrap:anywhere}
.receipt-order-id button {flex:none}
.execution-summary { display:flex; flex-direction:column; gap:3px; font-variant-numeric:tabular-nums; }
.receipt {
  padding: 6px 0;
  border-bottom: 1px solid #e6ecee;
  font-size: 11px;
}
.receipt > view:not(.close-settlement):not(.delivery),
.receipt-nav {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.fill-chart {
  display: block;
  margin: 3px 0 0;
  font-size: inherit;
}
.receipt-nav {
  padding-top: 4px;
}
</style>
