<template>
  <view class="panel orderbook">
    <view class="row-between">
      <view class="tabs">
        <button :class="['book-tab', { on: tab === 'book' }]" @click="tab = 'book'">盘口</button>
        <button :class="['book-tab', { on: tab === 'trades' }]" @click="tab = 'trades'">最新成交</button>
      </view>
      <view class="status" :title="updated ? stamp(updated) : ''">
        <view :class="['dot', { live }]" />
        {{ live ? '在线' : updated ? '快照' : '离线' }}
      </view>
    </view>
    <template v-if="tab === 'book'">
      <view class="book-row book-label">
        <text>价格({{ quote }})</text>
        <text>数量({{ base }})</text>
      </view>
      <template v-if="asks.length || bids.length">
        <button v-for="r in asks" :key="'a' + r[0]" class="book-row" @click="$emit('price', +r[0])">
          <view class="depth-bar ask" :style="{ width: bar(r) + '%' }" />
          <text class="down numeric">{{ price(r[0], quote) }}</text>
          <text class="numeric">{{ qty(r[1]) }}</text>
        </button>
        <view class="midprice">
          <text :class="['numeric', derivative || change==null ? '' : tone(change)]">{{ last==null?'—':price(last, quote) }}</text>
          <text class="tiny muted">{{ derivative ? '标记价格' : '最新价' }}</text>
        </view>
        <button v-for="r in bids" :key="'b' + r[0]" class="book-row" @click="$emit('price', +r[0])">
          <view class="depth-bar bid" :style="{ width: bar(r) + '%' }" />
          <text class="up numeric">{{ price(r[0], quote) }}</text>
          <text class="numeric">{{ qty(r[1]) }}</text>
        </button>
        <view class="book-balance"><view :style="{ width: buyRatio + '%' }" /></view>
        <view class="row-between tiny numeric">
          <text class="up">买 {{ num(buyRatio, 0) }}%</text>
          <text class="down">卖 {{ num(100 - buyRatio, 0) }}%</text>
        </view>
      </template>
      <Empty v-else title="盘口暂不可用" note="连接行情服务后自动更新" icon="layers" />
    </template>
    <template v-else>
      <view class="trade-print muted tiny">
        <text>时间</text>
        <text>价格</text>
        <text>数量</text>
      </view>
      <view v-for="(r, i) in prints.slice(0, 13)" :key="r[4] ?? i" class="trade-print numeric">
        <text class="muted">{{ clock(r[0]) }}</text>
        <text :class="r[3] ? 'down' : 'up'">{{ price(r[1], quote) }}</text>
        <text>{{ qty(r[2]) }}</text>
      </view>
      <Empty v-if="!prints.length" title="暂无最近成交" />
    </template>
  </view>
</template>
<script setup>
import { computed, ref } from 'vue'
import { useDepth } from '../services/detail.js'
import { price, qty, tone, clock, stamp, num } from '../utils/format.js'
import Empty from './Empty.vue'
const props = defineProps({
  symbol: String,
  base: String,
  quote: String,
  last: Number,
  change: { type: Number, default: 0 },
  derivative: Boolean,
  compact: Boolean
})
defineEmits(['price'])
const tab = ref('book')
const { book, prints, updated:bookUpdated, live:bookLive, tapeUpdated, tapeLive } = useDepth(
  computed(() => props.symbol),
  computed(() => props.derivative)
)
const updated = computed(()=>tab.value==='book'?bookUpdated.value:tapeUpdated.value)
const live = computed(()=>tab.value==='book'?bookLive.value:tapeLive.value)
const asks = computed(() => book.value.asks.slice(0, props.compact ? 5 : 7).reverse()),
  bids = computed(() => book.value.bids.slice(0, props.compact ? 5 : 7))
const largest = computed(() => Math.max(0.00000001, ...[...asks.value, ...bids.value].map((r) => +r[1])))
const bar = (r) => Math.max(2, (+r[1] / largest.value) * 93)
const buyRatio = computed(() => {
  const sum = (rows) => rows.reduce((s, r) => s + Number(r[1]), 0),
    b = sum(bids.value)
  return (b / (b + sum(asks.value) || 1)) * 100
})
</script>
<style scoped>
.orderbook {
  padding: 16px;
  overflow: hidden;
}
.book-tab {
  color: var(--muted);
  font-size: 13px;
  font-weight: 600;
  padding: 3px 6px 5px 0;
}
.book-tab.on {
  color: var(--ink);
}
.orderbook .status {
  font-size: 10px;
}
.book-row,
.trade-print {
  display: grid;
  grid-template-columns: 1fr 1fr;
  align-items: center;
  width: 100%;
  position: relative;
  text-align: left;
  font-size: 12px;
  line-height: 1.45;
  min-height: 23px;
  padding: 1px 3px;
}
.book-row text {
  z-index: 1;
}
.book-row text:last-child,
.trade-print text:last-child {
  text-align: right;
}
.book-label {
  color: var(--muted);
  font-size: 10px;
  margin: 9px 0 5px;
}
.depth-bar {
  position: absolute;
  right: 0;
  top: 1px;
  bottom: 1px;
}
.depth-bar.ask {
  background: #fceef1;
}
.depth-bar.bid {
  background: #e9f7f1;
}
.midprice {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 8px 0;
}
.midprice > .numeric {
  font-size: 21px;
  font-weight: 650;
}
.book-balance {
  height: 4px;
  margin: 12px 0 4px;
  background: #eb8192;
  border-radius: 3px;
  overflow: hidden;
}
.book-balance view {
  height: 100%;
  background: #38b28b;
}
.trade-print {
  grid-template-columns: 0.8fr 1fr 1fr;
  font-size: 11px;
}
.trade-print:first-of-type {
  margin-top: 8px;
}
.trade-print text:nth-child(2) {
  text-align: right;
}
@media (max-width: 720px) {
  .orderbook {
    padding: 11px;
  }
  .book-row {
    min-height: 22px;
    font-size: 11px;
  }
  .book-label {
    font-size: 9px;
  }
  .book-tab {
    font-size: 12px;
  }
  .midprice > .numeric {
    font-size: 17px;
  }
  .orderbook .status {
    font-size: 9px;
  }
}
</style>
