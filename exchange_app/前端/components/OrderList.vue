<template>
  <view class="panel pad">
    <view class="section-head">
      <text class="h2">{{ title }}</text>
      <button v-if="compact" class="text-btn" @click="go('orders/index')">
        全部订单
        <Icon name="right" :size="13" />
      </button>
    </view>
    <view class="tabs">
      <button
        v-for="g in groups"
        :key="g.key"
        :class="['tab', { on: filter === g.key }]"
        @click="filter = g.key"
      >
        {{ g.name }}{{ g.key === 'open' ? ' (' + openCount + ')' : '' }}
      </button>
    </view>
    <view v-for="o in shown" :key="o.id" class="order-line">
      <view class="row-between">
        <view class="inline gap8">
          <text :class="['side-label', o.side === 'buy' ? 'up-bg' : 'down-bg']">{{ direction(o) }}</text>
          <text class="strong">{{ o.symbol }}</text>
          <text class="tiny muted">{{ o.market === 'spot' ? '现货' : '永续' }}</text>
        </view>
        <button v-if="o.status === 'open'" class="chip" @click="cancel = o">撤单</button>
        <text v-else class="small muted">{{ o.status === 'filled' ? '已成交' : '已撤销' }}</text>
      </view>
      <view class="order-meta">
        <view>
          <text>类型</text>
          <text>{{ terms[o.type] }}{{ o.triggered ? ' · 已触发' : '' }}</text>
        </view>
        <view>
          <text>{{ o.status === 'filled' ? '成交价' : '委托价' }}</text>
          <text class="numeric">{{ price(o.fillPrice || o.limit, o.quote) }}</text>
        </view>
        <view>
          <text>数量</text>
          <text class="numeric">{{ qty(o.quantity) }}</text>
        </view>
        <view>
          <text>时间</text>
          <text>{{ stamp(o.at) }}</text>
        </view>
      </view>
      <view v-if="o.stop" class="tiny muted">触发价 {{ price(o.stop, o.quote) }}</view>
      <view v-if="o.fee" class="tiny muted">手续费 {{ qty(o.fee) }} {{ o.feeAsset }}</view>
    </view>
    <Empty
      v-if="!shown.length"
      :title="filter === 'open' ? '暂无当前委托' : '暂无订单记录'"
      :note="filter === 'open' ? '挂单后可在这里查看进度和撤单' : ''"
    />
    <Sheet v-if="cancel" title="撤销委托" @close="cancel = null">
      <view class="strong">{{ cancel.symbol }} · {{ direction(cancel) }}</view>
      <view class="form-tip section-gap">
        撤单后，冻结的 {{ qty(cancel.reserved) }} {{ cancel.reserveAsset }} 将返还至可用余额。
      </view>
      <button class="btn primary wide section-gap" :disabled="busy" @click="confirmCancel">
        确认撤单
      </button>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref } from 'vue'
import Icon from './Icon.vue'
import Sheet from './Sheet.vue'
import Empty from './Empty.vue'
import { account, action } from '../services/account.js'
import { cancelOrder } from '../services/ledger.js'
import { terms } from '../data/coins.js'
import { qty, price, stamp } from '../utils/format.js'
import { go } from '../utils/navigation.js'
const props = defineProps({
  title: { type: String, default: '委托记录' },
  market: String,
  compact: Boolean
})
const filter = ref('open'),
  cancel = ref(null),
  busy = ref(false)
const groups = [
  { key: 'open', name: '当前委托' },
  { key: 'history', name: '历史委托' },
  { key: 'filled', name: '成交记录' }
]
const list = computed(() =>
  account.value.orders.filter((o) => !props.market || o.market === props.market)
)
const openCount = computed(() => list.value.filter((o) => o.status === 'open').length)
const shown = computed(() => {
  const value = list.value.filter((o) =>
    filter.value === 'history' ? o.status !== 'open' : o.status === filter.value
  )
  return props.compact ? value.slice(0, 6) : value
})
function direction(o) {
  if (o.market === 'spot') return o.side === 'buy' ? '买入' : '卖出'
  if (o.intent === 'liquidate') return '强平'
  if (o.intent === 'close') return o.side === 'sell' ? '平多' : '平空'
  return o.side === 'buy' ? '开多' : '开空'
}
async function confirmCancel() {
  if (busy.value || !cancel.value) return
  busy.value = true
  const id = cancel.value.id
  if (await action((b) => cancelOrder(b, id), '已撤销委托')) cancel.value = null
  busy.value = false
}
</script>
<style scoped>
.order-line {
  padding: 15px 0;
  border-bottom: 1px solid var(--line);
}
.order-line:last-child {
  border-bottom: 0;
}
.side-label {
  font-size: 11px;
}
.order-meta {
  display: grid;
  grid-template-columns: 1fr 1fr 1fr 1.4fr;
  gap: 8px;
  margin: 9px 0 2px;
}
.order-meta > view {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 12px;
}
.order-meta > view > text:first-child {
  font-size: 11px;
  color: var(--muted);
}
@media (max-width: 540px) {
  .order-meta {
    grid-template-columns: 1fr 1fr;
  }
  .order-meta > view {
    align-items: baseline;
    justify-content: space-between;
    flex-direction: row;
    gap: 4px;
  }
  .order-meta > view:last-child {
    grid-column: 1/-1;
  }
}
</style>
