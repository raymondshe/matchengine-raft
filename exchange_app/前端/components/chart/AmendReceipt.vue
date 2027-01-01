<template>
  <view class="amend-receipt">
    <view class="row-between"
      ><text class="strong">{{ item.symbol }}/USDT · {{ walletName(item.wallet) }}</text
      ><text class="small">{{ amendMethods[item.method] }}</text></view
    >
    <text>{{ side }} · 限价 {{ fmt(item.oldPrice) }} → {{ fmt(item.price) }} USDT</text>
    <PricingSnapshot v-if="item.spotPeg" heading="本次改单取价" :quote="item.spotPeg" :order-id="item.id" :revision="item.revision" :zone="zone"/>
    <PricingSnapshot v-if="item.pricing" heading="本次改单取价" :quote="item.pricing" :order-id="item.id" :revision="item.revision" :zone="zone"/>
    <text
      >剩余数量 {{ fmt(item.oldRemaining) }} → {{ fmt(item.requestedRemaining) }} {{ item.symbol }}</text
    >
    <text v-if="item.preventedQuantity && item.preventedQuantity!=='0'">本次保护到期 {{ fmt(item.preventedQuantity) }} {{ item.symbol }}</text>
    <text>原单已成交 {{ fmt(item.filledBefore) }} · 本次成交 {{ fmt(item.filled) }} {{ item.symbol }}</text>
    <text>改单后{{ stateName(item.state) }} · 剩余 {{ fmt(item.remaining) }} {{ item.symbol }}</text>
    <text v-if="item.timeInForce==='POST_ONLY'">只挂单{{ item.venue==='perp' && item.state==='cancelled' ? ' · 新价会立即成交，余量已撤回' : '' }}</text>
    <text v-if="item.goodTillDate">原定到期时间 {{ deadlineLabel(item.goodTillDate) }}</text>
    <text>本单冻结 {{ fmt(item.reserveBefore) }} → {{ fmt(item.reserveAfter) }} {{ asset }}</text>
    <text class="amend-id">原委托 {{ item.originalId }}</text>
    <text v-if="item.id !== item.originalId" class="amend-id">新委托 {{ item.id }}</text>
    <text class="amend-id"
      >{{ chartDate(item.createdMs, zone, 'YYYY-MM-DD HH:mm:ss.SSS') }}
      {{ zoneOffsetLabel(item.createdMs, zone) }}</text
    >
    <button v-if="item.fillDetails" class="chip amend-fill-toggle" @click="showFills = !showFills">
      {{ showFills ? '收起本次逐笔成交' : '查看本次逐笔成交' }}
    </button>
    <OrderFills v-if="showFills && item.fillDetails" :amendment="item" :zone="zone" />
  </view>
</template>
<script setup>
import PricingSnapshot from './PricingSnapshot.vue'
import { deadlineLabel } from '../../utils/orderTicket.js'
import { computed, ref, watch } from 'vue'
import { amendMethods } from '../../utils/orderAmendments.js'
import { accountSide } from '../../utils/accountChart.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
import { zoneOffsetLabel, chartDate } from '../../utils/chart.js'
import { stateName, walletName } from '../../services/platform.js'
import OrderFills from './OrderFills.vue'
const p = defineProps({ item: Object, zone: { type: String, default: 'Asia/Shanghai' } })
const showFills = ref(false)
watch(() => p.item.revision, () => { showFills.value = false })
const asset = computed(() => (p.item.venue === 'perp' || p.item.side === 'buy' ? 'USDT' : p.item.symbol))
const side = computed(() =>
  accountSide(p.item.side, p.item.intent, p.item.venue === 'perp' ? 'futures' : 'spot')
)
</script>
<style scoped>
.amend-receipt {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 12px 0;
  font-size: 12px;
  line-height: 1.55;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  border-bottom: 1px solid #e8ecef;
}
.amend-id {
  font-size: 10px;
  color: #677781;
}
.amend-fill-toggle {
  align-self: flex-start;
  margin: 3px 0;
}
</style>
