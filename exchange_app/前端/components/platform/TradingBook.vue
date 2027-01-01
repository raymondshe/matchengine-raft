<template>
  <view class="panel pad trading-book" :class="{ 'follow-ticket': shortTicketBook }">
    <view class="book-head">
      <text class="h3">站内盘口</text>
      <button class="book-settings" aria-label="盘口设置" @click="settingsOpen = true">设置</button>
    </view>
    <view class="book-sub">
      <text class="book-state" :class="{ online: fresh }" role="status">{{ status }}</text>
      <text>{{ prefs.step === 'raw' ? '原始档' : prefs.step + ' 档距' }}</text>
    </view>
    <view class="book-columns book-label">
      <text>价格<text class="book-unit"> USDT</text></text>
      <text
        >{{ { quantity: '数量', size: '累计', amount: '累计额' }[prefs.measure]
        }}<text class="book-unit"> {{ prefs.measure === 'amount' ? 'USDT' : base }}</text></text
      >
    </view>
    <template v-for="side in visibleSides" :key="side">
      <view v-if="side === 'bids' && prefs.view === 'both'" class="book-mid">
        <text v-if="last" class="mid-price">{{ fmt(last) }}</text
        ><text>{{ last ? '最新成交' : '价差' }}</text>
        <text v-if="!last" class="mid-price">{{ fmt(book?.spread) }}</text>
      </view>
      <button
        v-for="row in levels[side]"
        :key="row.price"
        class="book-columns ladder-row"
        :class="[side, { selected: selection?.side === side && selection.price === row.price }]"
        :aria-label="
          (side === 'asks' ? '卖盘' : '买盘') +
          ' ' +
          row.price +
          '，' +
          bookOptions.measure[prefs.measure] +
          ' ' +
          row[prefs.measure]
        "
        :aria-pressed="selection?.side === side && selection.price === row.price"
        @click="choose(side, row)"
      >
        <view class="depth-bar" :style="{ width: row.bar + '%' }" />
        <text class="ladder-price" :class="{ long: row.price.length > 9 }">{{ row.price }}</text
        ><text>{{ row.display }}</text>
      </button>
      <text v-if="!levels[side].length && book" class="book-empty">{{
        side === 'asks' ? '暂无卖单' : '暂无买单'
      }}</text>
    </template>
    <text v-if="!book || error" class="book-empty">{{ error || '正在读取盘口…' }}</text>
    <button v-if="error || (book && !fresh)" class="book-retry" @click="retry">重新同步</button>
    <view v-if="selection" class="book-inspect">
      <template v-if="selected">
        <view class="inspect-title"
          ><text>{{ selection.side === 'asks' ? '卖盘' : '买盘' }} · {{ fmt(selected.price) }}</text>
          <button aria-label="关闭档位详情" @click="selection = null">×</button></view
        >
        <view v-for="item in details" :key="item[0]" class="inspect-row"
          ><text>{{ item[0] }}</text
          ><text>{{ item[1] }}</text></view
        >
        <button
          v-if="canFill && book?.step"
          class="use-price"
          :disabled="!fresh"
          @click="fill(selection.side, selected)"
        >
          填入实际档价 {{ fmt(selected.last) }}
        </button>
      </template>
      <text v-else>档位已移出盘口，请重新选择。</text>
    </view>
    <Sheet v-if="settingsOpen" title="盘口设置" @close="settingsOpen = false">
      <view class="book-pref" v-for="field in fields" :key="field.key">
        <text>{{ field.label }}</text
        ><view class="pref-options">
          <button
            v-for="(label, key) in bookOptions[field.key]"
            :key="key"
            :aria-pressed="String(prefs[field.key]) === key"
            :class="{ chosen: String(prefs[field.key]) === key }"
            @click="set(field.key, key)"
          >
            {{ label }}
          </button>
        </view>
      </view>
      <view class="book-pref"
        ><text>价格档距 · USDT</text
        ><view class="pref-options">
          <button
            v-for="step in steps"
            :key="step"
            :class="{ chosen: prefs.step === step }"
            :aria-pressed="prefs.step === step"
            @click="set('step', step)"
          >
            {{ step === 'raw' ? '原始' : step }}
          </button>
        </view></view
      >
      <view v-if="canFill" class="quick-pref"
        ><view
          ><text>点价切换买卖</text
          ><text class="muted">普通开仓或现货委托，点卖盘买入、点买盘卖出。</text></view
        >
        <switch
          :checked="prefs.quickSide"
          color="#13795f"
          @change="set('quickSide', $event.detail.value)"
        />
      </view>
      <button class="book-done" @click="settingsOpen = false">完成</button>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch } from 'vue'
import Sheet from '../Sheet.vue'
import { useMarketDepth } from '../../services/marketDepth.js'
import { localDepthSteps } from '../../utils/marketDepth.js'
import {
  bookAverage,
  bookOptions,
  bookSettings,
  bookSettingsKey,
  ladderRows
} from '../../utils/tradingBook.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'

const p = defineProps({ base: String, venue: String, last: String, canFill: Boolean, followTicket: Boolean })
const emit = defineEmits(['price'])
const prefs = ref(bookSettings(uni.getStorageSync(bookSettingsKey)))
const fields = [
  { key: 'view', label: '显示方向' },
  { key: 'rows', label: '每侧行数' },
  { key: 'measure', label: '数量栏' }
]
const steps = ['raw', ...localDepthSteps]
const source = computed(() => 'venue-' + p.venue),
  symbol = computed(() => p.base + 'USDT')
const { book, fresh, mode, error, retry } = useMarketDepth(source, symbol, () => prefs.value.step)
const selection = shallowRef(null),
  settingsOpen = ref(false)
const visibleSides = computed(() => (prefs.value.view === 'both' ? ['asks', 'bids'] : [prefs.value.view]))
const levels = computed(() => ({
  asks: ladderRows(book.value, 'asks', prefs.value),
  bids: ladderRows(book.value, 'bids', prefs.value)
}))
const shortTicketBook = computed(() =>
  p.followTicket && book.value && !error.value && !selection.value && !settingsOpen.value &&
  visibleSides.value.reduce((count, side) => count + Math.max(1, levels.value[side].length), 0) <= 10
)
const selected = computed(
  () =>
    selection.value && levels.value[selection.value.side].find((r) => r.price === selection.value.price)
)
const details = computed(() => {
  const r = selected.value
  if (!r) return []
  const values = [
    ['本档 ' + p.base, fmt(r.quantity)],
    ['累计 ' + p.base, fmt(r.size)],
    ['累计 USDT', fmt(r.amount)],
    ['累计均价', fmt(bookAverage(r))]
  ]
  if (r.count)
    values.unshift([
      '实际 ' + r.count + ' 档',
      r.first === r.last ? fmt(r.first) : fmt(r.first) + ' 至 ' + fmt(r.last)
    ])
  return values
})
const status = computed(() =>
  fresh.value
    ? { poll: '定时查询', ledger: '实时推送' }[mode.value] || '已同步'
    : error.value
      ? '连接中断'
      : book.value
        ? '待同步'
        : '连接中'
)
watch(
  [source, symbol, () => prefs.value.step, () => prefs.value.view, () => prefs.value.rows],
  () => {
    selection.value = null
  },
  { flush: 'sync' }
)
function set(field, value) {
  prefs.value = bookSettings({ ...prefs.value, [field]: value })
  uni.setStorageSync(bookSettingsKey, prefs.value)
}
function choose(side, row) {
  selection.value = { side, price: row.price }
  if (!book.value?.step) fill(side, row)
}
function fill(side, row) {
  const current = book.value?.[side].find((r) => r.price === row.price)
  if (
    !p.canFill ||
    !fresh.value ||
    !current ||
    current.last !== row.last ||
    !visibleSides.value.includes(side)
  )
    return
  emit('price', {
    source: source.value,
    symbol: symbol.value,
    price: current.last ?? current.price,
    direction: prefs.value.quickSide ? (side === 'asks' ? 'buy' : 'sell') : null
  })
}
</script>
<style scoped>
.trading-book {
  min-width: 0;
  align-self: start;
}
@media (min-width: 360px) and (min-height: 640px) {
  .follow-ticket {
    position: sticky;
    top: calc(73px + var(--status-bar-height, 0px));
  }
}
@media (min-width: 360px) and (max-width: 720px) and (min-height: 640px) {
  .follow-ticket { top: calc(60px + var(--status-bar-height, 0px)); }
}
.book-head,
.book-sub,
.inspect-title,
.quick-pref {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
}
.book-settings,
.book-retry,
.inspect-title button {
  background: transparent;
  color: #51616c;
  border: 0;
  font-size: 11px;
  line-height: 24px;
  padding: 0 2px;
  margin: 0;
}
.book-sub,
.book-label,
.book-empty,
.book-mid > text {
  color: #64727d;
  font-size: 11px;
}
.book-sub {
  flex-wrap: wrap;
  margin: 2px 0 8px;
}
.book-state.online {
  color: #147659;
}
.book-columns {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  align-items: center;
  gap: 2px;
}
.book-columns > text:last-child {
  text-align: right;
}
.book-label {
  line-height: 16px;
  border-bottom: 1px solid #e7ebee;
  padding: 0 2px 4px;
}
.book-unit {
  white-space: nowrap;
  margin-left: 2px;
}
.ladder-row {
  width: 100%;
  box-sizing: border-box;
  text-align: left;
  border: 0;
  border-radius: 2px;
  background: #fff;
  position: relative;
  padding: 3px 2px;
  margin: 0;
  min-height: 26px;
  line-height: 1.2;
  font-size: 12px;
  font-weight: 500;
  color: #25313a;
  font-variant-numeric: tabular-nums;
}
.ladder-row > text {
  position: relative;
  overflow-wrap: anywhere;
}
.ladder-row.asks .ladder-price {
  color: #b13d53;
}
.ladder-row.bids .ladder-price {
  color: #08775b;
}
.depth-bar {
  position: absolute;
  right: 0;
  top: 2px;
  bottom: 2px;
  background: #fbeaec;
  pointer-events: none;
}
.bids .depth-bar {
  background: #e2f4ec;
}
.ladder-row.selected {
  box-shadow: inset 0 0 0 1px #acbac1;
}
.ladder-row.selected .depth-bar {
  top: 2px;
  bottom: 2px;
  right: 1px;
  max-width: calc(100% - 2px);
}
.book-mid {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 3px 6px;
  border-block: 1px solid #e7ebee;
  margin: 3px 0;
  padding: 6px 2px;
}
.book-mid .mid-price {
  color: #26343e;
  font-size: 15px;
  font-weight: 650;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.book-empty {
  display: block;
  line-height: 1.5;
  padding: 8px 1px;
  overflow-wrap: anywhere;
}
.book-inspect {
  background: #f5f7f8;
  border-radius: 6px;
  padding: 6px;
  margin-top: 7px;
  font-size: 11px;
}
.inspect-title {
  font-weight: 650;
  overflow-wrap: anywhere;
  line-height: 1.35;
}
.inspect-title button {
  font-size: 16px;
  padding: 0 4px;
}
.inspect-row {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  gap: 1px 4px;
  margin-top: 3px;
}
.inspect-row > text:first-child {
  color: #5e6d77;
}
.inspect-row > text:last-child {
  margin-left: auto;
  text-align: right;
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
}
.use-price,
.book-done {
  width: 100%;
  margin: 8px 0 0;
  padding: 6px 4px;
  border: 0;
  border-radius: 6px;
  background: #ffe8a3;
  color: #493807;
  font-size: 12px;
  line-height: 1.35;
}
.use-price:disabled {
  opacity: 0.48;
}
.book-pref {
  display: grid;
  gap: 6px;
  margin-bottom: 13px;
  font-size: 13px;
  color: #374550;
}
.pref-options {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.pref-options button {
  margin: 0;
  padding: 5px 10px;
  border: 1px solid #e3e8eb;
  border-radius: 5px;
  background: white;
  color: #4c5c66;
  font-size: 12px;
  line-height: 18px;
}
.pref-options .chosen {
  color: #26333c;
  background: #f0f3f5;
  border-color: #7b8a93;
}
.quick-pref {
  align-items: center;
  font-size: 13px;
}
.quick-pref > view {
  display: grid;
  gap: 3px;
}
.quick-pref .muted {
  font-size: 11px;
}
.book-done {
  min-height: 36px;
  background: #ffdb72;
  margin-top: 13px;
}
@media (min-width: 360px) and (max-width: 600px) {
  .ladder-row {
    font-size: 11px;
  }
  .ladder-price.long {
    font-size: 10px;
  }
  .book-label {
    font-size: 10px;
    line-height: 1.35;
  }
  .book-sub {
    font-size: 10px;
  }
  .book-unit {
    display: block;
    margin-left: 0;
    color: #71808b;
    font-size: 9px;
  }
  .book-columns {
    grid-template-columns: minmax(0, 1.07fr) minmax(0, 0.93fr);
  }
}
</style>
