<template>
  <view class="condition-history">
    <view class="row-between"
      ><text class="strong">合约条件开仓</text
      ><button class="chip" :disabled="busy" @click="read">刷新</button></view
    >
    <view v-if="!id" class="filters"
      ><button
        v-for="s in states"
        :key="s"
        class="chip"
        :class="{ chosen: filter === s }"
        @click="filter = s"
      >
        {{ conditionalStates[s] || '全部' }}
      </button></view
    >
    <text v-if="error || notice" class="small down block">{{ error || notice }}</text>
    <view v-for="p in items" :key="p.id" class="condition-record">
      <view class="row-between"
        ><text class="strong"
          >{{ p.symbol }}/USDT · {{ p.side === 'buy' ? '条件开多' : '条件开空' }} {{ p.leverage }}×</text
        ><text class="small">{{ conditionalStates[p.state] }}</text></view
      >
      <text class="block small"
        >{{ sourceName(p.workingType) }}{{ directionText(p.direction) }} {{ p.triggerPrice }} USDT</text
      >
      <text class="block small"
        >{{
          p.type === 'market'
            ? '保护市价'
            : p.priceMatch
              ? priceMatchLabel(p.priceMatch)
              : '限价 ' + p.price + ' USDT'
        }}
        · {{ p.quantity }} {{ p.symbol }} · {{ p.timeInForce }}</text
      >
      <text v-if="p.goodTillDate" class="block tiny muted">截止 {{ deadlineLabel(p.goodTillDate) }}</text>
      <text class="block tiny muted">设单 {{ stamp(p.createdMs) }} · 参考价 {{ p.reference.price }}</text>
      <text v-if="p.protectionBps != null" class="block tiny muted"
        >价差保护 {{ p.protectionBps / 100 }}%</text
      >
      <view v-if="p.observation" class="observation">
        <text class="block small">条件满足于 {{ stamp(p.observation[p.observation.source].atMs) }}</text>
        <text v-if="p.observation.mark" class="block small">标记价 {{ p.observation.mark.price }} USDT</text>
        <text v-if="p.observation.contract" class="block small"
          >合约成交价 {{ p.observation.contract.price }} USDT · #{{ p.observation.contract.fillSeq }}</text
        >
      </view>
      <text v-if="p.child" class="block small"
        >子单{{ stateName(p.child.state) }} · 已成交 {{ p.child.filled }} / {{ p.child.quantity }}
        {{ p.symbol }}</text
      >
      <text v-if="p.reason" class="block small">{{ p.reason }}</text>
      <text class="block tiny muted" selectable>条件单号 {{ p.id }}</text>
      <view class="links"
        ><button
          class="text-btn small"
          @click="livePage('conditionalOpenChart', { order: p.id, zone: chartZoneParam(zone) })"
        >
          K 线复盘
        </button>
        <button v-if="p.child" class="text-btn small" @click="child = p.child.id">子单回报</button>
        <button v-if="p.state === 'armed'" class="text-btn small" @click="confirm = p.id">撤销条件</button>
        <button class="text-btn small" @click="contactReceipt({ type: 'perp_condition', id: p.id })">
          联系客户服务
        </button>
      </view>
      <view v-if="confirm === p.id && p.state === 'armed'" class="observation"
        ><text class="small block">撤销这笔尚未触发的条件开仓？</text>
        <button class="chip" :disabled="sending" @click="cancel(p.id)">确认撤销</button
        ><button class="chip" :disabled="sending" @click="confirm = ''">返回</button></view
      >
    </view>
    <text v-if="!items.length && !error" class="block tiny muted">{{
      busy ? '读取中…' : '暂无符合条件的开仓记录'
    }}</text>
    <view v-if="trail.length || next" class="row-between"
      ><button class="chip" :disabled="!trail.length || busy" @click="back">上一页</button
      ><button class="chip" :disabled="!next || busy" @click="forward">下一页</button></view
    >
    <Sheet v-if="child" title="开仓子单回报" @close="child = ''"
      ><OrderFills :order-id="child" :owner="owner" :zone="zone"
    /></Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import Sheet from '../Sheet.vue'
import OrderFills from '../chart/OrderFills.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { request, command, token, livePage, contactReceipt, stateName } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { conditionalStates, sourceName, directionText, validConditional } from '../../utils/perpConditions.js'
import { deadlineLabel } from '../../utils/orderTicket.js'
import {
  chartClockLabel,
  preferredChartZone,
  chartPreferenceKey,
  zoneName,
  chartZoneParam
} from '../../utils/chart.js'
import { priceMatchLabel } from '../../utils/priceMatch.js'
const props = defineProps({ owner: String, id: String, symbol: String, revision: Number })
const visible = useChartVisibility(),
  filter = ref(''),
  confirm = ref(''),
  child = ref(''),
  notice = ref(''),
  sending = ref(false)
const states = ['', ...Object.keys(conditionalStates)]
const zone = computed(() => preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
const stamp = (t) => chartClockLabel(t, zone.value, 'YYYY-MM-DD HH:mm:ss.SSS') + ' ' + zoneName(zone.value)
const path = computed(() => {
  if (!visible.value || !props.owner) return ''
  const q = Object.entries({ id: props.id, symbol: props.symbol, state: props.id ? '' : filter.value })
    .filter(([, v]) => v)
    .map(([k, v]) => k + '=' + encodeURIComponent(v))
    .join('&')
  return '/perp/conditions' + (q ? '?' + q : '')
})
const { items, busy, error, read, next, trail, forward, back } = useExitPages(path, {
  token,
  request,
  interval: 5000,
  revision: () => props.revision,
  validate: (r) =>
    r.scope === 'mine' &&
    r.owner === props.owner &&
    r.items.every(
      (p) =>
        validConditional(p) &&
        p.owner === props.owner &&
        (!props.id || props.id === p.id) &&
        (!props.symbol || p.symbol === props.symbol) &&
        (props.id || !filter.value || p.state === filter.value)
    )
})
watch(
  [path, token],
  () => {
    confirm.value = ''
    child.value = ''
    notice.value = ''
    sending.value = false
  },
  { flush: 'sync' }
)
async function cancel(id) {
  if (sending.value || !items.value.some((p) => p.id === id && p.state === 'armed')) return
  const session = token.value,
    page = path.value
  sending.value = true
  notice.value = ''
  try {
    await command({ kind: 'cancel_perp_conditional', id })
    if (session === token.value && page === path.value) {
      confirm.value = ''
      await read()
    }
  } catch (e) {
    if (session === token.value && page === path.value) {
      notice.value = e.message
      await read()
    }
  } finally {
    if (session === token.value && page === path.value) sending.value = false
  }
}
</script>
<style scoped>
.condition-history,
.condition-record {
  display: grid;
  gap: 7px;
}
.condition-record {
  border-top: 1px solid var(--line);
  padding: 12px 0;
  overflow-wrap: anywhere;
}
.filters,
.links {
  display: flex;
  gap: 5px;
  flex-wrap: wrap;
}
.filters .chip,
.links .text-btn {
  margin: 0;
}
.links {
  column-gap: 14px;
}
.chosen {
  background: #eaedf0;
  color: #23282c;
  font-weight: 600;
}
.observation {
  background: #f6f7f8;
  border-radius: 6px;
  padding: 8px;
}
</style>
