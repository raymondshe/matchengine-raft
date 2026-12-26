<template>
  <view class="margin-history">
    <view class="row-between">
      <text class="strong">保证金调整记录</text>
      <button class="text-btn" :disabled="busy" @click="read">刷新记录</button>
    </view>
    <text v-if="error" class="small down block" role="alert">{{ error }}</text>
    <view v-for="item in items" :key="item.id" class="list-row">
      <view>
        <text class="strong"
          >{{ item.symbol }} · {{ item.side === 'long' ? '多仓' : '空仓' }} ·
          {{ item.automatic ? '自动追加' : item.direction === 'add' ? '追加' : '取回' }} {{ item.amount }} USDT</text
        >
        <text class="small muted block">保证金 {{ item.marginBefore }} → {{ item.marginAfter }} USDT</text>
        <text class="tiny muted block">标记价 {{ item.mark }} · {{ when(item.createdMs / 1000) }}</text>
        <text class="tiny muted block" selectable>流水号 {{ item.id }}</text>
        <button v-if="item.automatic" class="text-btn" @click="livePage('alerts',{section:'guard',order:item.id})">查看自动追加回执</button>
      </view>
    </view>
    <text v-if="!items.length && !busy && !error" class="small muted block">暂无保证金调整记录</text>
    <view v-if="trail.length || next" class="row-between">
      <button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button>
      <text class="tiny muted">第 {{ trail.length + 1 }} 页</text>
      <button class="chip" :disabled="busy || !next" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { request, token, when, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, contract: String, revision: Number })
const visible = useChartVisibility()
const scope = computed(() =>
  visible.value && p.owner
    ? '/positions/margin/history' + (p.contract ? '?contract=' + encodeURIComponent(p.contract) : '')
    : ''
)
const { items, trail, next, error, busy, forward, back, read } = useExitPages(scope, {
  token,
  request,
  revision: computed(() => p.revision),
  validate: (page) =>
    page.owner === p.owner &&
    page.items.every(
      (item) =>
        item.owner === p.owner &&
        (!p.contract || item.contract === p.contract) &&
        typeof item.id === 'string' &&
        ['add', 'remove'].includes(item.direction)
    )
})
</script>
<style scoped>
.margin-history {
  display: grid;
  gap: 9px;
  padding-top: 10px;
}
</style>
