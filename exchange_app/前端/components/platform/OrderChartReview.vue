<template>
  <view class="stack order-chart-review">
    <view v-if="order" class="panel pad">
      <text class="strong">{{ order.symbol }}/USDT · {{ walletName(order.wallet) }}</text>
      <PricingSnapshot v-if="pricingPoint" :quote="page.pricing" :zone="zone" :rank="replayRank" interactive @select-rank="replayRank=$event"/>
      <template v-else-if="expiryPoint">
        <text class="block numeric">到期限价 {{ order.price }} USDT · 余量 {{ order.expiry.quantity }} {{ order.symbol }}</text>
        <text class="block small">截止 {{ chartDate(order.goodTillDate, zone, 'YYYY-MM-DD HH:mm:ss') }} {{ zoneOffsetLabel(order.goodTillDate, zone) }}</text>
        <text class="block small muted">处理 {{ chartClockLabel(order.expiry.atMs, zone, 'YYYY-MM-DD HH:mm:ss.SSS') }} · {{ expiryRelease(order) }}</text>
      </template>
      <template v-else-if="selected">
        <text class="block numeric">实际成交价 {{ fmt(selected.price) }} USDT · {{ fmt(selected.quantity) }} {{ order.symbol }}</text>
        <text class="block small">{{ accountSide(order.side,order.intent,order.wallet) }} · 成交额 {{ fmt(selected.amount) }} USDT</text>
        <text v-if="selected.commission" class="block small">本笔手续费 {{selected.commission.paid}} {{selected.commission.asset}} · {{selected.role==='maker'?'挂单':'吃单'}} {{feePercent(selected.commission.ratePpm)}}</text>
        <text v-if="selected.commission?.bnbDiscount" class="block tiny muted">{{bnbFeeNote(selected.commission.bnbDiscount)}}</text>
        <text v-if="selected.commission && selected.commission.waived!=='0'" class="block small">平仓费用减免 {{selected.commission.waived}} {{selected.commission.asset}}</text>
        <text v-if="selected.settlement" class="block small fill-settlement">本笔平仓盈亏 {{ selected.settlement.realizedPnl }} USDT · 合约 USDT 可用变动 {{ selected.settlement.walletChange }}</text>
        <SpotDelivery v-if="order.venue==='spot'" :order="order.id" :fill="selected.seq" :zone="zone" />
        <view v-for="r in selected.marginRepayments" :key="r.id" class="fill-repayment">
          <text class="small block">{{ r.source==='fill'?'本笔成交还款':'本笔成交价差退还' }} {{ r.amount }} {{ r.asset }}</text>
          <text class="tiny muted block" selectable>本金 {{ r.principal }} · 利息 {{ r.interest }} {{ r.asset }} · 流水 {{ r.id }}</text>
        </view>
        <text class="block small muted fill-stamp">{{ chartDate(selected.atMs, zone, executionTimePattern(selected)) }} {{ zoneOffsetLabel(selected.atMs, zone) }} · #{{ selected.seq }}</text>
        <button class="text-btn fund-support" @click="contactReceipt({type:'order',id:order.id})">咨询这笔委托</button>
      </template>
      <template v-else>
        <text class="block small">{{ priceOriginLabel(chartOrigin, zone) }}</text>
        <text class="block numeric">初始取价 {{ order.chartPrice.price }} USDT</text>
      </template>
      <QuoteMarketInfo v-if="order.quoteOrder" :key="order.id" :item="order.quoteOrder" :symbol="order.symbol" :side="order.side" :zone="zone" compact/>
    </view>
    <ChartPanel
      v-if="order"
      :key="order.id + (selected?.seq || '')"
      :symbol="order.symbol + 'USDT'"
      :venue="order.venue"
      :risk-mark="order.wallet.startsWith('margin:')"
      :initial-reference="pricingPoint || expiryPoint || (selected ? undefined : chartOrigin)"
      :initial-fill="selected"
      :initial-zone="initialZone"
      @zone-change="zone = $event"
    />
    <view v-else class="panel pad">
      <text>{{ error || (busy ? '正在读取委托回执…' : expiry ? '这笔委托暂无定时到期回执' : isFill ? '没有可查询的本单成交' : '这笔委托没有 K 线取价记录') }}</text>
      <button v-if="error" class="chip" @click="read">重试</button>
    </view>
  </view>
</template>
<script setup>
import {accountSide} from '../../utils/accountChart.js'
import QuoteMarketInfo from './QuoteMarketInfo.vue'
import SpotDelivery from './SpotDelivery.vue'
import {feePercent,bnbFeeNote} from '../../utils/tradeFees.js'
import {validFillRepayments} from '../../utils/marginConditions.js'
import { computed, ref } from 'vue'
import ChartPanel from '../ChartPanel.vue'
import PricingSnapshot from '../chart/PricingSnapshot.vue'
import { pricingReference } from '../../utils/priceMatch.js'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { token, profile, request, walletName, contactReceipt } from '../../services/platform.js'
import { validOrderRecord, priceOriginLabel, expiryReference, expiryRelease } from '../../utils/orderTicket.js'
import { zoneOffsetLabel, chartDate, chartClockLabel, chartPreferenceKey, preferredChartZone } from '../../utils/chart.js'
import { executionTimePattern, validOrderFill, formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
const props = defineProps({ id: String, initialZone: String, expiry: Boolean, pricing: {type:String,default:null}, fill: { type: String, default: null } })
const visible = useChartVisibility()
const zone = ref(props.initialZone || preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
const isFill = computed(() => props.fill !== null)
const path = computed(() => {
  if (!props.id || !visible.value || (isFill.value && !/^[1-9]\d{0,18}$/.test(props.fill))) return ''
  if(props.pricing!==null && !/^(0|[1-9]\d{0,18})$/.test(props.pricing)) return ''
  return '/orders/receipt?order=' + encodeURIComponent(props.id) + (isFill.value ? '&fill=' + props.fill : props.pricing!==null ? '&pricingRevision='+props.pricing : '')
})
const { page, error, busy, read } = useExitPages(path, {
  request,
  token,
  validate: (r) =>
    r.owner === profile.value?.user?.id &&
    r.order === props.id &&
    r.detail?.id === props.id &&
    validOrderRecord(r.detail) &&
    (props.pricing===null || (r.pricingRevision===props.pricing && !!pricingReference(r.pricing,r.detail.symbol,r.detail.side))) &&
    (!isFill.value || (r.items.length === 1 && r.items[0].seq === props.fill && validOrderFill(r.items[0]) && validFillRepayments(r.items[0],r.detail) && (!r.items[0].settlement || r.items[0].settlement.order===props.id)))
})
const selected = computed(() => isFill.value && page.value
  ? { ...page.value.items[0], orderTime: page.value.detail.created * 1000 }
  : null)
const expiryPoint = computed(()=>props.expiry ? expiryReference(page.value?.detail) : null)
const replayRank=ref(undefined)
const pricingPoint = computed(()=>props.pricing!==null && page.value ? pricingReference(page.value.pricing,page.value.detail.symbol,page.value.detail.side,replayRank.value,page.value.items[0]) : null)
const order = computed(() => ((props.pricing!==null ? pricingPoint.value : props.expiry ? expiryPoint.value : selected.value || page.value?.detail?.chartPrice) ? page.value.detail : null))
const chartOrigin = computed(() => {
  const current = order.value
  const origin = current?.chartPrice
  return current?.wallet?.startsWith('margin:') && origin?.source === 'venue-mark'
    ? { ...origin, source: 'venue-margin-mark' } : origin
})
</script>
