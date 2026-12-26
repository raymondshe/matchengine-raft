<template>
  <view class="market-depth">
    <view class="depth-heading"
      ><text class="pair">{{ base }} / {{ quote }}</text>
      <text class="depth-status" :class="{ live: fresh }">{{ status }}</text>
    </view>
    <view class="depth-tabs" v-if="sources.length > 1">
      <button
        v-for="s in sources"
        :key="s"
        :class="{ chosen: source === s }"
        :aria-pressed="source === s"
        @click="source = s"
      >
        {{ depthSources[s] }}
      </button>
    </view>
    <text v-else class="muted source-label">{{ depthSources[source] }}</text>
    <view class="depth-quotes numeric" v-if="book">
      <view
        ><text>买一</text
        ><text class="up">{{ fmt(book.bids[0]?.first ?? book.bids[0]?.price) }}</text></view
      >
      <view
        ><text>卖一</text
        ><text class="down">{{ fmt(book.asks[0]?.first ?? book.asks[0]?.price) }}</text></view
      >
      <view
        ><text>{{ book.spread?.startsWith('-') ? '交叉价差' : '价差' }}</text
        ><text>{{ fmt(book.spread) }}</text></view
      >
    </view>
    <view v-if="raw.book.value || groupSize !== 'raw'" class="plot-block">
      <view class="depth-options"
        ><view class="depth-tabs depth-spans">
          <button v-for="s in spans" :key="s" :class="{ chosen: span === s }" @click="setSpan(s)">
            {{ s === 'all' ? '全部' : '±' + s + '%' }}
          </button> </view
        ><button class="depth-unit" @click="byQuote = !byQuote">
          {{ byQuote ? '金额' : '数量' }} ⇄
        </button></view
      >
      <view class="depth-caption">
        <text>累计{{ byQuote ? '金额' : '数量' }} · {{ byQuote ? quote : base }}</text>
        <button class="depth-group-toggle" :aria-expanded="groupMenu" @click="groupMenu = !groupMenu">
          档距 · {{ groupSize === 'raw' ? '原始' : fmt(groupSize) }} ▾
        </button>
      </view>
      <view v-if="groupMenu" class="depth-tabs depth-groups" :aria-label="'价格档距 · ' + quote">
        <button
          v-for="size in groups"
          :key="size"
          :class="{ chosen: size === groupSize }"
          @click="pickGroup(size)"
        >
          {{ size === 'raw' ? '原始' : fmt(size) }}
        </button>
      </view>
      <template v-if="plot">
        <view class="depth-graph">
          <DepthCanvas
            :plot="plot"
            :selection="selected ? { side: selected.side, price: selected.price } : null"
            @pick="choose"
          />
          <view class="depth-yaxis">
            <text>{{ axis(plot.ceiling) }}</text
            ><text>{{ halfDepthLabel }}</text
            ><text>0</text>
          </view>
          <view class="depth-axis numeric"
            ><text v-for="(label, i) in priceLabels" :key="i">{{ label }}</text></view
          >
        </view>
        <view class="depth-inspect" v-if="selected">
          <view class="row-between"
            ><text class="strong" :class="selected.side === 'bids' ? 'up' : 'down'"
              >{{ selected.side === 'bids' ? '买盘' : '卖盘' }} · {{ fmt(selected.price) }}</text
            >
            <view class="step-controls"
              ><button aria-label="上一价格档" :disabled="selected.index === 0" @click="step(-1)">
                ‹
              </button>
              <button
                aria-label="下一价格档"
                :disabled="selected.index === points.length - 1"
                @click="step(1)"
              >
                ›
              </button></view
            ></view
          >
          <view class="depth-grid numeric">
            <view
              ><text>本档 · {{ base }}</text
              ><text>{{ fmt(selected.quantity) }}</text></view
            >
            <view
              ><text>累计 · {{ base }}</text
              ><text>{{ fmt(selected.size) }}</text></view
            >
            <view
              ><text>累计 · {{ quote }}</text
              ><text>{{ fmt(selected.amount) }}</text></view
            >
          </view>
          <text v-if="selected.count" class="band-prices">
            组内 {{ selected.count }} 档 · 实际价 {{ fmt(selected.first)
            }}{{ selected.last !== selected.first ? ' 至 ' + fmt(selected.last) : '' }}
          </text>
          <button
            v-if="allowFill && source === 'venue-' + venue"
            class="depth-fill"
            :disabled="!fresh"
            @click="fill"
          >
            {{ selected.count ? '填入实际档价 ' + fmt(selected.last) : '填入委托价格' }}
          </button>
        </view>
        <text v-else class="depth-notice">{{
          points.length ? '所选档位已移出盘口，点图可重新取价' : '此价格区间内暂无挂单档位'
        }}</text>
        <view class="estimate">
          <view class="row-between"
            ><text class="strong">按量估算</text
            ><view class="depth-tabs depth-dir">
              <button
                v-for="d in ['buy', 'sell']"
                :key="d"
                :class="{ chosen: direction === d }"
                @click="direction = d"
              >
                {{ d === 'buy' ? '买入' : '卖出' }}
              </button>
            </view></view
          >
          <view class="estimate-input"
            ><input
              v-model="quantity"
              class="numeric"
              type="digit"
              maxlength="40"
              placeholder="输入数量"
            /><text>{{ base }}</text></view
          >
          <template v-if="estimate">
            <view class="depth-grid numeric">
              <view
                ><text>预计均价</text><text>{{ fmt(estimate.average) }}</text></view
              >
              <view
                ><text>最末档价</text><text>{{ fmt(estimate.worst) }}</text></view
              >
              <view
                ><text>相对最优价</text
                ><text>{{ estimate.slippage === null ? '—' : estimate.slippage + '%' }}</text></view
              >
            </view>
            <text class="estimate-summary"
              >覆盖 {{ fmt(estimate.quantity) }} {{ base }} · {{ fmt(estimate.amount) }} {{ quote }}</text
            >
            <text v-if="estimate.remaining !== '0'" class="depth-notice"
              >{{ estimate.truncated ? '可见档位外待核对' : '挂单量不足' }} · 余
              {{ fmt(estimate.remaining) }} {{ base }}</text
            >
          </template>
          <text v-else-if="quantity.trim()" class="depth-notice">{{
            raw.fresh.value ? '请输入有效的正数' : '原始盘口待同步，暂缓估算'
          }}</text>
        </view>
      </template>
      <text v-else class="depth-empty">{{
        book ? '当前盘口暂无挂单' : error || '正在读取所选档距…'
      }}</text>
    </view>
    <view v-else-if="book" class="depth-empty">当前盘口暂无挂单</view>
    <view v-else-if="!error" class="depth-empty">正在读取盘口…</view>
    <text v-if="error" class="depth-notice">{{ error }}</text>
    <view class="depth-foot"
      ><view>
        <text v-if="book"
          >{{ book.bids.length }} 档买盘 · {{ book.asks.length }} 档卖盘<text
            v-if="book.bidLimitReached || book.askLimitReached"
          >
            · 每侧最多 100 档</text
          ></text
        >
        <text v-if="book && book.asOf"
          >{{ source.startsWith('venue-') ? '盘口版本时间' : '交易所更新' }} {{ clock(book.asOf) }}</text
        >
        <text v-else-if="book">读取于 {{ clock(book.checkedAt) }}</text>
        <text v-if="groupSize !== 'raw'">{{
          serverGroup ? '每侧最多显示 100 个完整价格组。' : '按行情源每侧可见的前 100 个原始价位合并。'
        }}</text>
        <text v-if="estimate"
          >估算按当前对手盘最优 100 个原始价位计算，实际成交以委托回报为准。</text
        > </view
      ><button v-if="error || (!fresh && book)" @click="retry">重试</button></view
    >
  </view>
</template>
<script setup>
import { ref, computed, watch } from 'vue'
import Decimal from 'decimal.js'
import DepthCanvas from './DepthCanvas.vue'
import {
  depthSources,
  depthPlot,
  sweep,
  groupDepth,
  depthSteps,
  localDepthSteps
} from '../../utils/marketDepth.js'
import { useMarketDepth } from '../../services/marketDepth.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
import { zoneOffsetLabel, chartDate } from '../../utils/chart.js'
const p = defineProps({
  symbol: String,
  base: String,
  quote: String,
  venue: String,
  initial: String,
  zone: String,
  allowFill: Boolean
})
const emit = defineEmits(['fill'])
const source = ref(p.initial),
  span = ref('all'),
  groupSize = ref('raw'),
  groupMenu = ref(false),
  byQuote = ref(false),
  choice = ref(null),
  quantity = ref(''),
  direction = ref('buy')
const spans = ['0.5', '1', '2', 'all']
const sources = computed(() => [
  ...new Set([p.initial, ...(p.venue ? ['venue-' + p.venue, p.venue === 'perp' ? 'perp' : 'spot'] : [])])
])
watch(
  () => p.initial,
  (s) => (source.value = s)
)
watch([source, () => p.symbol], () => {
  choice.value = null
  quantity.value = ''
  groupSize.value = 'raw'
  groupMenu.value = false
})
const pair = computed(() => p.symbol)
const serverGroup = computed(() => source.value.startsWith('venue-') && groupSize.value !== 'raw')
const raw = useMarketDepth(source, pair)
const bands = useMarketDepth(source, pair, groupSize, serverGroup)
const feed = computed(() => (serverGroup.value ? bands : raw))
const book = computed(() => feed.value.book.value)
const mode = computed(() => feed.value.mode.value)
const fresh = computed(() => feed.value.fresh.value)
const error = computed(() => feed.value.error.value)
function retry() {
  feed.value.retry()
  if (serverGroup.value) raw.retry()
}
const groups = computed(() => [
  'raw',
  ...(source.value.startsWith('venue-') ? localDepthSteps : depthSteps(raw.book.value))
])
const grouped = computed(() => groupDepth(book.value, groupSize.value))
const plot = computed(() => depthPlot(grouped.value, span.value, byQuote.value))
const points = computed(() => {
  const g = plot.value
  if (!g) return []
  return [...g.bids, ...g.asks].filter((r) => r.price).sort((a, b) => a.x - b.x)
})
const selected = computed(() => {
  const list = points.value,
    b = grouped.value
  if (!list.length || !b) return null
  const wanted =
    choice.value || list.find((r) => r.price === b.bids[0]?.price && r.side === 'bids') || list[0]
  const index = list.findIndex((r) => r.side === wanted.side && r.price === wanted.price)
  if (index < 0) return null
  const row = b[wanted.side].find((r) => r.price === wanted.price)
  return { ...row, side: wanted.side, index }
})
const estimate = computed(
  () => raw.fresh.value && sweep(raw.book.value, direction.value, quantity.value.trim())
)
const status = computed(() =>
  fresh.value
    ? { ledger: '实时推送', 'upstream-http': '公开定时推送', poll: '定时查询' }[mode.value] || '已同步'
    : book.value
      ? '快照 · 待更新'
      : error.value
        ? '暂不可用'
        : '连接中'
)
const clock = (t) => chartDate(t, p.zone, 'MM-DD HH:mm:ss') + (' ' + zoneOffsetLabel(t, p.zone))
const axis = (v) => fmt(new Decimal(v).toSignificantDigits(8).toFixed())
const halfDepthLabel = computed(() => axis(new Decimal(plot.value.ceiling).div(2).toFixed()))
const priceLabels = computed(() => {
  const values = [plot.value.min, plot.value.center, plot.value.max]
  const labels = values.map(axis)
  return new Set(labels).size === 3 ? labels : values.map((v) => fmt(v))
})
function pickGroup(value) {
  groupSize.value = value
  groupMenu.value = false
  choice.value = null
}
function choose(point) {
  if (points.value.some((r) => r.price === point.price && r.side === point.side))
    choice.value = { side: point.side, price: point.price }
}
function step(n) {
  const r = points.value[(selected.value?.index ?? -1) + n]
  if (r) choose(r)
}
function setSpan(s) {
  span.value = s
  choice.value = null
}
function fill() {
  if (fresh.value && selected.value && p.allowFill && source.value === 'venue-' + p.venue)
    emit('fill', {
      source: source.value,
      symbol: p.symbol,
      price: selected.value.last ?? selected.value.price
    })
}
</script>
<style scoped>
.market-depth {
  color: #1d2932;
  font-size: 13px;
}
.depth-heading,
.depth-options,
.depth-caption,
.depth-axis,
.depth-foot,
.depth-inspect > .row-between,
.estimate > .row-between {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.pair {
  font-size: 18px;
  font-weight: 700;
}
.depth-status,
.source-label,
.depth-foot,
.depth-caption,
.depth-axis {
  color: #667681;
  font-size: 11px;
}
.depth-status.live {
  color: #08755e;
}
.depth-tabs,
.step-controls {
  display: flex;
  gap: 3px;
  flex-wrap: wrap;
}
.depth-tabs button,
.depth-unit,
.step-controls button,
.depth-foot button,
.depth-fill {
  font-size: 12px;
  min-height: 28px;
  padding: 3px 8px;
  line-height: 20px;
  border: 0;
  border-radius: 5px;
  color: #52626d;
  background: #f3f5f6;
}
.depth-tabs {
  margin: 7px 0;
}
.depth-tabs .chosen,
.depth-fill {
  background: #fff3ca;
  color: #715300;
}
.step-controls button {
  min-width: 29px;
  font-size: 17px;
}
.market-depth button:disabled {
  opacity: 0.38;
}
.depth-quotes,
.depth-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 6px 10px;
}
.depth-quotes {
  margin: 9px 0 6px;
}
.depth-quotes > view,
.depth-grid > view,
.depth-foot > view {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.depth-quotes > view > text:first-child,
.depth-grid > view > text:first-child {
  color: #687781;
  font-size: 11px;
}
.depth-quotes > view > text:last-child {
  font-weight: 600;
}
.depth-quotes,
.depth-grid,
.estimate-summary {
  overflow-wrap: anywhere;
}
.depth-caption,
.depth-axis {
  font-variant-numeric: tabular-nums;
}
.depth-caption {
  margin: 3px 0 0;
}
.depth-axis {
  margin-top: 3px;
}
.depth-axis > text {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
}
.depth-axis > text:nth-child(2) {
  text-align: center;
}
.depth-axis > text:last-child {
  text-align: right;
}
.depth-inspect {
  background: #f7f9fa;
  border-radius: 7px;
  padding: 8px 10px;
  margin-top: 9px;
}
.depth-grid {
  margin-top: 6px;
  font-variant-numeric: tabular-nums;
  font-size: 12px;
}
.depth-fill {
  margin-top: 6px;
}
.estimate {
  margin-top: 10px;
  border-top: 1px solid #e8edef;
}
.estimate-input {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 9px;
  border: 1px solid #dfe5e8;
  border-radius: 6px;
}
.estimate-input input {
  flex: 1;
  min-width: 0;
  font-size: 13px;
}
.estimate-input text {
  color: #697780;
  font-size: 11px;
}
.estimate-summary,
.depth-notice,
.source-label {
  display: block;
  margin-top: 6px;
}
.depth-notice {
  font-size: 12px;
  color: #935520;
}
.depth-foot {
  margin-top: 10px;
  line-height: 1.45;
  align-items: flex-start;
}
.depth-empty {
  padding: 24px 0;
  text-align: center;
  color: #677883;
}
.depth-graph {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 0 5px;
}
.depth-yaxis {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  align-items: flex-end;
  max-width: 66px;
  overflow-wrap: anywhere;
  color: #687780;
  font: 10px/1.2 sans-serif;
  font-variant-numeric: tabular-nums;
}
.depth-group-toggle {
  background: transparent;
  color: #53616d;
  border: 0;
  font-size: 11px;
  min-height: 25px;
  padding: 2px 1px;
}
.band-prices {
  display: block;
  margin-top: 5px;
  color: #52626d;
  font-size: 11px;
}
</style>
