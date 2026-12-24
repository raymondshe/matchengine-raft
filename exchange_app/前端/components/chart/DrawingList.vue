<template>
  <view class="drawing-list">
    <view class="drawing-list-head"
      ><text>{{ symbol }} · {{ sourceName }} · {{ zoneName(zone) }}</text
      ><text>{{ items.length }} 条</text></view
    >
    <text v-if="error" class="warning-text block" role="status">{{ error }}</text>
    <text v-if="!items.length" class="small muted block">本行情来源尚无画线。</text>
    <view v-for="r in pageItems" :key="r.id" class="drawing-record">
      <view class="drawing-row">
        <button class="drawing-title" :aria-expanded="selected === r.id" @click="toggle(r.id)">
          <text>{{ drawingLabel(r.name) }}</text>
          <text class="drawing-summary">{{ format(r.points[0].value) }} {{ unit }}</text>
        </button>
        <button
          class="drawing-action"
          :aria-pressed="r.lock"
          @click="$emit('change', r.id, 'lock', !r.lock)"
        >
          {{ r.lock ? '解锁' : '锁定' }}
        </button>
        <button
          class="drawing-action"
          :aria-pressed="r.visible"
          @click="$emit('change', r.id, 'visible', !r.visible)"
        >
          {{ r.visible ? '隐藏' : '显示' }}
        </button>
      </view>
      <view v-if="selected === r.id" class="drawing-detail">
        <view class="drawing-anchor" v-for="(p, i) in r.points" :key="i">
          <view class="drawing-anchor-row"
            ><text>{{ letters[i] }} · {{ format(p.value) }} {{ unit }}</text>
            <text>{{ chartClockLabel(p.timestamp, zone, 'YYYY-MM-DD HH:mm:ss') }}</text></view
          >
          <view class="drawing-actions">
            <button @click="$emit('point', r, i, 'locate')">定位 K 线</button>
            <button v-if="canAlert && p.value > 0" @click="$emit('point', r, i, 'alert')">
              设价格提醒
            </button>
            <button v-if="canQuote && p.value > 0" @click="$emit('point', r, i, 'order')">
              取价下单
            </button>
          </view>
        </view>
        <view v-if="deleting === r.id && !r.lock" class="drawing-actions remove-confirm">
          <text>删除这条{{ drawingLabel(r.name) }}？</text><button @click="deleting = ''">保留</button>
          <button class="remove" @click="$emit('change', r.id, 'delete')">确认删除</button>
        </view>
        <button v-else-if="!r.lock" class="remove" @click="deleting = r.id">删除画线</button>
      </view>
    </view>
    <view v-if="pages > 1" class="drawing-pages">
      <button :disabled="page === 1" @click="turn(-1)">上一页</button
      ><text>{{ page }} / {{ pages }}</text>
      <button :disabled="page === pages" @click="turn(1)">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import { chartClockLabel, zoneName } from '../../utils/chart.js'
import { drawingLabel } from '../../utils/chartDrawings.js'
import { decimalPlaces, num } from '../../utils/pricePrecision.js'
const props = defineProps({
  items: Array,
  symbol: String,
  sourceName: String,
  unit: String,
  zone: String,
  digits: Number,
  error: String,
  canQuote: Boolean,
  canAlert: Boolean
})
defineEmits(['point', 'change'])
const letters = ['A', 'B', 'C'],
  perPage = 6
const page = ref(1),
  selected = ref(''),
  deleting = ref('')
const pages = computed(() => Math.max(1, Math.ceil(props.items.length / perPage)))
const pageItems = computed(() =>
  props.items
    .slice()
    .reverse()
    .slice((page.value - 1) * perPage, page.value * perPage)
)
const format = (value) => num(value, Math.max(props.digits, Math.min(8, decimalPlaces(value))), props.digits)
watch(pages, (n) => {
  if (page.value > n) page.value = n
})
watch(pageItems, (rows) => {
  if (!rows.some((r) => r.id === selected.value)) {
    selected.value = ''
    deleting.value = ''
  }
})
function toggle(id) {
  selected.value = selected.value === id ? '' : id
  deleting.value = ''
}
function turn(n) {
  page.value += n
  selected.value = ''
  deleting.value = ''
}
</script>
<style scoped>
.drawing-list {
  min-width: 0;
}
.drawing-list-head,
.drawing-row,
.drawing-anchor-row,
.drawing-pages,
.drawing-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.drawing-list-head,
.drawing-anchor-row,
.drawing-pages {
  justify-content: space-between;
}
.drawing-list-head,
.drawing-pages {
  font-size: 12px;
  color: #636e79;
  padding: 6px 0;
}
.drawing-record {
  border-bottom: 1px solid var(--line);
}
.drawing-row {
  min-height: 46px;
}
.drawing-title {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 3px 8px;
  text-align: left;
  font-size: 13px;
  font-weight: 600;
}
.drawing-summary,
.drawing-anchor-row {
  font-variant-numeric: tabular-nums;
}
.drawing-summary {
  color: #5f6973;
  font-size: 11px;
  font-weight: 400;
  overflow-wrap: anywhere;
}
.drawing-action,
.drawing-pages button,
.drawing-actions button,
.drawing-detail > .remove {
  flex: none;
  border: 1px solid #e4e7eb;
  border-radius: 5px;
  background: white;
  padding: 4px 8px;
  min-height: 29px;
  font-size: 12px;
  color: #46545e;
}
.drawing-detail {
  background: #f6f7f8;
  border-radius: 6px;
  padding: 0 8px 7px;
  margin: 0 0 6px;
}
.drawing-anchor {
  padding: 7px 0;
  border-bottom: 1px solid #e3e7e9;
  margin-bottom: 6px;
}
.drawing-anchor-row {
  align-items: baseline;
  flex-wrap: wrap;
  font-size: 12px;
  margin-bottom: 5px;
}
.drawing-anchor-row text:last-child {
  color: #626d78;
  font-size: 11px;
}
.drawing-actions {
  flex-wrap: wrap;
}
.drawing-actions button {
  font-size: 11px;
}
.drawing-detail .remove {
  color: #a44453;
}
.remove-confirm {
  font-size: 12px;
}
.drawing-pages {
  padding-top: 9px;
}
</style>
