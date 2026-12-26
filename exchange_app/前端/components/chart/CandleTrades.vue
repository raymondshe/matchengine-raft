<template>
  <view class="execution-list">
    <view class="execution-heading">
      <view
        ><text>{{ symbol }} · {{ periodName[frame] }}</text>
        <text
          >{{ chartDate(time, zone, 'YYYY-MM-DD HH:mm:ss') }} {{ zoneOffsetLabel(time, zone) }}</text
        ></view
      >
      <button :disabled="busy" @click="load(null, 0)">刷新</button>
    </view>
    <view v-if="account && summary" class="execution-summary">
      <text :class="side === 'buy' ? 'up' : 'down'"
        >{{ side === 'buy' ? '买入' : '卖出' }} · {{ summary.trades }} 笔</text
      >
      <text>均价 {{ tradeAverage(summary, precision) }} {{ quote }}</text>
      <text
        >{{ formatTradeAmount(summary.baseVolume) }} {{ base }} ·
        {{ formatTradeAmount(summary.quoteVolume) }} {{ quote }}</text
      >
    </view>
    <view class="execution-row execution-labels"
      ><text>{{ account ? '时间 / 角色' : '时间 / 主动方' }}</text
      ><text>价格 · {{ quote }}</text
      ><text>数量 · {{ base }}</text
      ><text>成交额 · {{ quote }}</text></view
    >
    <view :key="trail[page] || 'initial'" class="execution-body">
      <view v-for="r in rows" :key="r.seq" class="execution-row">
        <view class="execution-time"
          ><text>{{
            chartClockLabel(r.time, zone, dayPattern + (r.timePrecision === 'ms' ? 'HH:mm:ss.SSS' : 'HH:mm:ss'))
          }}</text>
          <text v-if="account" :class="side === 'buy' ? 'up' : 'down'"
            >{{ accountSide(side, r.intent, account) }} ·
            {{ r.liquidity === 'maker' ? '挂单' : r.liquidity === 'taker' ? '吃单' : '角色未记录' }}</text
          >
          <text v-else :class="r.takerSide === 'buy' ? 'up' : r.takerSide === 'sell' ? 'down' : ''">{{
            r.takerSide === 'buy' ? '主动买入' : r.takerSide === 'sell' ? '主动卖出' : '方向未记录'
          }}</text></view
        >
        <text>{{ formatTradeAmount(r.price) }}</text
        ><text>{{ formatTradeAmount(r.quantity) }}</text
        ><text>{{ formatTradeAmount(r.quoteVolume) }}</text>
        <button v-if="canQuote && canUseRow(r)" class="text-btn execution-quote" @click="emit('quote',printOf(r))">按此笔取价</button>
        <text v-if="account" class="execution-order" selectable>委托号 {{ r.orderId }}</text>
      </view>
      <text v-if="!rows.length && !error" class="execution-message">{{
        busy ? '正在读取逐笔成交…' : '此根 K 线暂无成交'
      }}</text>
    </view>
    <view v-if="error" class="execution-error"
      ><text>{{ error }}</text
      ><button @click="load(attempt.cursor, attempt.index)">重试</button></view
    >
    <view class="execution-pages">
      <button :disabled="busy || page <= 0" @click="load(trail[page - 1], page - 1)">上一页</button>
      <text>{{ busy ? '读取中…' : '第 ' + (page + 1) + ' 页' }}</text>
      <button :disabled="busy || !next" @click="load(next, page + 1)">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onBeforeUnmount } from 'vue'
import { request } from '../../services/platform.js'
import { zoneOffsetLabel, chartDate, chartClockLabel, periodName, nextBucket } from '../../utils/chart.js'
import { formatTradeAmount, readTradeActivity, tradeAverage } from '../../utils/tradeActivity.js'
import { accountSide } from '../../utils/accountChart.js'
import { executionOrigin } from '../../utils/orderTicket.js'
const props = defineProps({
  symbol: String,
  source: String,
  frame: String,
  time: Number,
  zone: String,
  base: String,
  quote: String,
  account: String,
  side: String,
  precision: Number,
  canQuote: Boolean
})
const emit=defineEmits(['quote'])
const printOf=r=>({seq:r.seq,atMs:r.time,precision:r.timePrecision,price:r.price})
const canUseRow=r=>!!executionOrigin(printOf(r),props.symbol,props.source,props.frame)
const dayPattern = computed(() => {
  const from = chartDate(props.time, props.zone, 'YYYY-MM-DD')
  const to = chartDate(nextBucket(props.time, props.frame) - 1, props.zone, 'YYYY-MM-DD')
  if (from === to) return ''
  return from.slice(0, 4) === to.slice(0, 4) ? 'MM-DD ' : 'YYYY-MM-DD '
})
const summary = shallowRef(null),
  rows = shallowRef([]),
  trail = ref([]),
  next = ref(null),
  page = ref(0),
  busy = ref(false),
  error = ref('')
let generation = 0,
  attempt = { cursor: null, index: 0 }
async function load(cursor, index) {
  const version = ++generation
  attempt = { cursor, index }
  busy.value = true
  error.value = ''
  const params = {
    symbol: props.symbol,
    source: props.source,
    interval: props.frame,
    openTime: props.time,
    limit: 30
  }
  if (cursor) params.cursor = cursor
  if (props.account) {
    params.account = props.account
    params.side = props.side
  }
  const query = Object.entries(params)
    .map(([k, v]) => k + '=' + encodeURIComponent(v))
    .join('&')
  try {
    const result = await request((props.account ? '/klines/mine/trades?' : '/klines/trades?') + query)
    if (version !== generation) return
    if (
      result?.source !== props.source ||
      result.symbol !== props.symbol ||
      result.openTime !== props.time ||
      result.interval !== props.frame ||
      (props.account && (result.account !== props.account || result.side !== props.side)) ||
      !Array.isArray(result.rows) ||
      typeof result.cursor !== 'string'
    )
      throw new Error('逐笔成交来源或时间不匹配')
    if (props.account && !cursor) summary.value = readTradeActivity(result.summary)
    rows.value = result.rows
    trail.value = [...trail.value.slice(0, index), result.cursor]
    next.value = result.nextCursor
    page.value = index
  } catch (e) {
    if (version === generation) error.value = e.message || '逐笔成交暂时无法读取'
  } finally {
    if (version === generation) busy.value = false
  }
}
watch(
  () => [props.source, props.symbol, props.frame, props.time, props.account, props.side],
  () => {
    rows.value = []
    summary.value = null
    trail.value = []
    next.value = null
    page.value = 0
    load(null, 0)
  },
  { immediate: true }
)
onBeforeUnmount(() => {
  generation++
})
</script>
<style scoped>
.execution-quote{grid-column:1/-1;justify-self:end;font-size:11px}
.execution-summary {
  display: flex;
  align-items: center;
  gap: 5px 12px;
  flex-wrap: wrap;
  padding: 9px 0 2px;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.execution-row .execution-order {
  grid-column: 1/-1;
  text-align: left;
  color: #697680;
  font-size: 10px;
}
.execution-heading,
.execution-pages,
.execution-error {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.execution-heading > view {
  display: grid;
  gap: 3px;
  font-size: 13px;
  font-weight: 600;
}
.execution-heading > view > :last-child,
.execution-labels,
.execution-pages > text,
.execution-message {
  color: #66737e;
  font-size: 11px;
  font-weight: 400;
}
.execution-heading button,
.execution-pages button,
.execution-error button {
  padding: 7px 10px;
  border-radius: 6px;
  background: #f4f6f7;
  color: #36444f;
  font-size: 12px;
}
button[disabled] {
  opacity: 0.45;
}
.execution-row {
  display: grid;
  grid-template-columns: minmax(0, 1.15fr) repeat(3, minmax(0, 1fr));
  align-items: center;
  gap: 5px;
  padding: 7px 0;
  border-bottom: 1px solid #edf0f2;
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}
.execution-row > :not(:first-child) {
  text-align: right;
  overflow-wrap: anywhere;
}
.execution-labels {
  margin-top: 10px;
}
.execution-time {
  display: grid;
  gap: 2px;
}
.execution-time > :last-child {
  font-size: 10px;
}
.execution-body {
  max-height: 45vh;
  overflow-y: auto;
}
.execution-message {
  display: block;
  padding: 15px 0;
}
.execution-pages,
.execution-error {
  margin-top: 12px;
}
.execution-error {
  color: #9b3c50;
  font-size: 12px;
}
</style>
