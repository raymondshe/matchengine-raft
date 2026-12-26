<template>
  <view class="close-history">
    <view class="row-between"><text class="strong">{{contract?'本仓位平仓明细':'本人平仓明细'}}</text><button class="text-btn" :disabled="busy" @click="read">刷新</button></view>
    <text v-if="error" class="small down block" role="alert">{{ error }}</text>
    <view v-for="r in items" :key="r.seq" class="close-history-item">
      <view class="row-between"><text class="strong">{{r.symbol}} / USDT · {{ r.quantity }} {{r.symbol}}</text><text class="small">{{r.role==='maker'?'挂单':'吃单'}}</text></view>
      <text class="tiny muted block">{{chartDate(r.atMs,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss.SSS')}} 北京时间 · 成交 #{{ r.fill }}</text>
      <CloseSettlement :info="r" />
      <button class="text-btn" @click="livePage('fillChart',{order:r.order,fill:r.fill})">回看成交 K 线</button>
    </view>
    <text v-if="!items.length && !busy && !error" class="small muted block">暂无已关联的逐笔平仓结算</text>
    <view v-if="trail.length || next" class="row-between">
      <button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button>
      <text class="tiny muted">第 {{ trail.length+1 }} 页</text>
      <button class="chip" :disabled="busy || !next" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import CloseSettlement from './CloseSettlement.vue'
import { chartDate } from '../../utils/chart.js'
import { validCloseRow } from '../../utils/closeSettlement.js'
import { request, token, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, contract: String })
const visible = useChartVisibility()
const path = computed(()=>p.owner && visible.value ? '/positions/settlements?scope=mine'+(p.contract?'&contract='+encodeURIComponent(p.contract):'') : '')
const { items,next,trail,read,forward,back,error,busy } = useExitPages(path,{
  request,token,validate:r=>r.scope==='mine' && r.owner===p.owner && r.items.every(i=>validCloseRow(i) && (!p.contract || i.contract===p.contract || i.settledContract===p.contract))
})
</script>
<style scoped>
.close-history { display:grid; gap:8px; }
.close-history-item { padding:8px 0; border-bottom:1px solid var(--line); }
</style>
