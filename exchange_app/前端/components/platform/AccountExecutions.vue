<template>
  <view class="panel pad own-executions">
    <view class="section-head"><text class="h3">我的最近成交</text><AccountFeedStatus /></view>
    <text v-if="last" class="small muted block account-order-status">
      最近委托 · {{ last.side === 'buy' ? '买入' : '卖出' }} · {{ status }} · 剩余 {{ last.remaining }}
      {{ symbol }}
    </text>
    <view v-for="r in rows" :key="r.seq + r.order" class="list-row">
      <view>
        <text :class="r.side === 'buy' ? 'up strong' : 'down strong'"
          >{{ r.side === 'buy' ? '买入' : '卖出' }} {{ r.quantity }} {{ symbol }}</text
        >
        <text class="small muted block"
          >{{ chartDate(r.atMs, zone, 'MM-DD HH:mm:ss.SSS') }} {{ zoneOffsetLabel(r.atMs, zone)
          }}{{ r.role ? (r.role === 'maker' ? ' · 挂单成交' : ' · 吃单成交') : '' }}</text
        >
      </view>
      <view class="align-r">
        <text class="numeric">{{ formatTradeAmount(r.price) }} USDT</text>
        <button class="text-btn own-fill-chart" @click="replay(r)">成交 K 线</button>
      </view>
    </view>
    <text v-if="!rows.length" class="small muted block">最近账户成交中暂无本交易对记录</text>
    <button class="text-btn" @click="livePage('orders',{section:'executions',mode:wallet,symbol})">全部成交记录</button>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import Decimal from 'decimal.js'
import AccountFeedStatus from './AccountFeedStatus.vue'
import { livePage } from '../../services/platform.js'
import { formatTradeAmount } from '../../utils/tradeActivity.js'
import { zoneOffsetLabel, chartDate, chartZoneParam } from '../../utils/chart.js'
const p = defineProps({ feed: Object, wallet: String, symbol: String, zone: String })
const mine = (r) => r?.wallet === p.wallet && r.symbol === p.symbol
const rows = computed(() => (p.feed?.executions || []).filter(mine).slice(0, 5))
const last = computed(() => (mine(p.feed?.latestOrder) ? p.feed.latestOrder : null))
const status = computed(() => {
  const r = last.value
  if (r.state === 'open')
    return new Decimal(r.quantity).minus(r.stp_prevented).gt(r.remaining) ? '部分成交' : '挂单中'
  return { filled: '全部成交', expired: '已到期', cancelled: '已撤单', expired_in_match: '自成交保护已撤回' }[
    r.state
  ]
})
function replay(r) {
  livePage('fillChart', { order: r.order, fill: r.seq, zone: chartZoneParam(p.zone) })
}
</script>
<style scoped>
.own-fill-chart {
  display: block;
  margin-left: auto;
}
.account-order-status {
  margin: 6px 0 12px;
}
</style>
