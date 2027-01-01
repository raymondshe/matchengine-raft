<template>
  <view class="trade-activity">
    <view class="activity-metrics">
      <view v-if="!range" class="activity-item">
        <text>成交量 · {{ base }}</text
        ><text>{{ formatTradeAmount(activity?.baseVolume ?? volume) }}</text>
      </view>
      <template v-if="activity">
        <view class="activity-item"
          ><text>成交额 · {{ quote }}</text
          ><text>{{ formatTradeAmount(activity.quoteVolume) }}</text></view
        >
        <view class="activity-item"
          ><text>成交笔数</text><text>{{ formatTradeAmount(activity.trades) }}</text></view
        >
        <view class="activity-item"
          ><text>成交均价 · {{ quote }}</text
          ><text>{{ tradeAverage(activity, precision) }}</text></view
        >
      </template>
    </view>
    <template v-if="split">
      <view class="flow-heading">
        <text>主动买卖占比</text>
        <view class="flow-modes">
          <button :class="{ selected: !byQuote }" :aria-pressed="!byQuote" @click="byQuote = false">
            按数量
          </button>
          <button :class="{ selected: byQuote }" :aria-pressed="byQuote" @click="byQuote = true">
            按金额
          </button>
        </view>
      </view>
      <view class="flow-sides">
        <text class="buy-side"
          >主动买入 {{ split.buyPercent === null ? '—' : split.buyPercent + '%' }}</text
        >
        <text class="sell-side"
          >主动卖出 {{ split.sellPercent === null ? '—' : split.sellPercent + '%' }}</text
        >
      </view>
      <view v-if="split.buyPercent !== null" class="flow-bar" aria-hidden="true">
        <view :style="{ width: split.buyPercent + '%' }" />
      </view>
      <view class="flow-sides side-amounts"
        ><text>{{ split.buy }} {{ unit }}</text
        ><text>{{ split.sell }} {{ unit }}</text></view
      >
    </template>
    <text v-else class="flow-unavailable">{{
      activity
        ? '该时段缺少主动买卖方向记录'
        : range
          ? '当前可视区间的成交明细不完整'
          : '此根 K 线暂无成交额和笔数记录'
    }}</text>
  </view>
</template>
<script setup>
import { ref, computed } from 'vue'
import { formatTradeAmount, tradeAverage, aggressorSplit } from '../../utils/tradeActivity.js'
const props = defineProps({
  activity: Object,
  volume: Number,
  base: String,
  quote: String,
  precision: Number,
  range: Boolean
})
const byQuote = ref(false)
const unit = computed(() => (byQuote.value ? props.quote : props.base))
const split = computed(() => aggressorSplit(props.activity, byQuote.value))
</script>
<style scoped>
.trade-activity {
  padding: 7px 0;
  font-size: 11px;
  color: #26323b;
  font-variant-numeric: tabular-nums;
}
.activity-metrics {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 4px 14px;
}
.activity-item {
  display: flex;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 2px 5px;
  align-items: baseline;
}
.activity-item > :first-child,
.flow-heading,
.flow-unavailable {
  color: #65727d;
}
.activity-item > :last-child,
.side-amounts > * {
  overflow-wrap: anywhere;
}
.flow-heading,
.flow-sides {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.flow-heading {
  margin-top: 8px;
}
.flow-modes {
  display: flex;
  gap: 2px;
}
.flow-modes button {
  padding: 3px 8px;
  min-height: 24px;
  border-radius: 5px;
  font-size: 10px;
  color: #66727b;
}
.flow-modes button.selected {
  background: #fff3cd;
  color: #745800;
}
.buy-side {
  color: #087d60;
}
.sell-side {
  color: #b13c52;
}
.flow-sides {
  margin-top: 3px;
}
.flow-bar {
  display: flex;
  height: 4px;
  margin: 4px 0;
  border-radius: 2px;
  overflow: hidden;
  background: #d44d64;
}
.flow-bar > * {
  height: 100%;
  background: #0d9976;
}
.side-amounts {
  align-items: flex-start;
  color: #596673;
  font-size: 10px;
}
.side-amounts > * {
  min-width: 0;
}
.side-amounts > :last-child {
  text-align: right;
}
.flow-unavailable {
  display: block;
  margin-top: 4px;
}
</style>
