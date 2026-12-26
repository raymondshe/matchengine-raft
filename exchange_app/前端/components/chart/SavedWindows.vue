<template>
  <view class="saved-windows">
    <view class="row-between"
      ><text class="strong">已存复盘区间</text>
      <button class="chart-link save-visible-window" :disabled="!current" @click="save">
        保存图上可见区间
      </button></view
    >
    <view v-for="w in items" :key="windowKey(w)" class="window-row">
      <button class="open-window" @click="$emit('open', w)">
        <text class="small">{{ rangeDateLabel({ ...w, timed: true }, w.zone) }}</text>
        <text class="tiny muted block"
          >{{ symbol }} · {{ periodName[w.frame] }} · {{ zoneName(w.zone)
          }}{{ w.barCapacity ? ' · 每屏约 ' + w.barCapacity + ' 根' : ''
          }}{{ w.anchorPercent != null ? ' · 左 ' + w.anchorPercent + '%' : '' }}</text
        >
      </button>
      <button class="chart-link" aria-label="移除此复盘区间" @click="remove(w)">移除</button>
    </view>
    <text v-if="notice" class="small block" role="status">{{ notice }}</text>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import { chartWindowLimit, readWindows, visibleWindow, windowKey } from '../../utils/chartWindows.js'
import { rangeDateLabel, periodName, zoneName } from '../../utils/chart.js'
import { platformApiOrigin } from '../../services/platform.js'
const p = defineProps({
  source: String,
  symbol: String,
  frame: String,
  zone: String,
  visible: Object,
  anchorPercent: Number
})
defineEmits(['open'])
const key = computed(() =>
  [
    'exchange.chart.windows.v1',
    p.source.startsWith('venue-') ? platformApiOrigin : 'public',
    p.source,
    p.symbol
  ].join('/')
)
const current = computed(() => visibleWindow(p.visible, p.frame, p.zone))
const items = ref([]),
  notice = ref('')
function read() {
  return readWindows(uni.getStorageSync(key.value))
}
watch(
  key,
  () => {
    try {
      items.value = read()
      notice.value = ''
    } catch {
      items.value = []
      notice.value = '无法读取本机复盘区间'
    }
  },
  { immediate: true }
)
function update(fn) {
  try {
    const list = fn(read())
    uni.setStorageSync(key.value, list)
    items.value = list
  } catch (e) {
    notice.value = e.message || '无法保存本机复盘区间'
  }
}
function save() {
  const w = visibleWindow(p.visible, p.frame, p.zone)
  if (!w) return
  if (Number.isInteger(p.anchorPercent)) w.anchorPercent = p.anchorPercent
  update((list) => {
    const rest = list.filter((r) => windowKey(r) !== windowKey(w))
    if (rest.length >= chartWindowLimit) throw Error('已存 8 个区间，请先移除一个')
    notice.value = '复盘区间已保存在此设备'
    return [w, ...rest]
  })
}
function remove(w) {
  update((list) => {
    notice.value = '区间已移除'
    return list.filter((r) => windowKey(r) !== windowKey(w))
  })
}
</script>
<style scoped>
.saved-windows {
  margin-top: 16px;
  padding-top: 12px;
  border-top: 1px solid #e3e6ea;
}
.window-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  border-bottom: 1px solid #eef0f2;
  gap: 7px;
}
.open-window {
  flex: 1;
  padding: 9px 0;
  text-align: left;
  background: #fff;
  color: #222b35;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
.open-window::after {
  border: 0;
}
.chart-link {
  background: transparent;
  color: #795a13;
  padding: 6px;
  font-size: 12px;
  line-height: 1.5;
  flex: none;
}
.chart-link::after {
  border: 0;
}
</style>
