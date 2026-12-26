<template>
  <view class="exit-history">
    <view class="history-head"
      ><text>合约平仓条件记录</text><button class="chip" :disabled="busy" @click="read">刷新</button></view
    >
    <button v-for="link in recovery" :key="link.symbol" class="chip pending-ladder" @click="livePage('exitLadder',link)">{{link.symbol}} 分档保护 · 核对原申请 ›</button>
    <view class="filters"><button v-for="[value,label] in filters" :key="value" class="chip" :class="{chosen:strategy===value}" @click="strategy=value">{{ label }}</button></view>
    <text v-if="error" class="down small block">{{ error }}</text>
    <ExitPlanStatus v-for="p in items" :key="p.id" :plan="p" @changed="changed" />
    <text v-if="!items.length && !error" class="muted small block">{{
      busy ? '正在读取…' : '暂无记录'
    }}</text>
    <view v-if="next || trail.length" class="history-head"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><text>第 {{ trail.length + 1 }} 页</text
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import { computed, ref,watch } from 'vue'
import { venueSymbols } from '../../utils/venueMarkets.js'
import { ladderSlot,pendingLink } from '../../utils/exitLadder.js'
import ExitPlanStatus from '../chart/ExitPlanStatus.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { request, refresh, token, profile,livePage,platformApiOrigin } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { validExitPlan } from '../../utils/positionExits.js'
const visible = useChartVisibility()
const recovery=ref([])
watch([visible,()=>profile.value?.user?.id,token],([shown,owner,session])=>{
  recovery.value=[]
  if(!shown||!owner||!session)return
  for(const symbol of venueSymbols.perp){
    try{
      const p=uni.getStorageSync(ladderSlot(platformApiOrigin,owner,symbol))
      const link=pendingLink(p,owner,symbol)
      if(link)recovery.value.push(link)
    }catch{ /* The history list remains available when local storage is unavailable. */ }
  }
},{immediate:true})
const strategy = ref('all'), filters = [['all','全部'],['fixed','固定止盈止损'],['trailing','跟踪止损']]
const { items, trail, next, error, busy, forward, back, read } = useExitPages(
  computed(() => (visible.value && profile.value?.user?.id ? '/positions/exits?strategy='+strategy.value : '')),
  {
    token,
    request,
    validate: (r) => r.scope === 'mine' && r.owner === profile.value?.user?.id &&
      r.items.every(p => validExitPlan(p) && p.owner === r.owner && (strategy.value === 'all' || p.strategy === strategy.value)),
    interval: 4500
  }
)
function changed() {
  read()
  refresh(false)
}
</script>
<style scoped>
.pending-ladder{margin:0 5px 8px 0;color:#805200;background:#fff5d6}
.filters { display:flex; gap:6px; padding-bottom:7px }
.filters .chosen { background:#eef1f3; color:#18252f; font-weight:650 }
.history-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
  padding: 8px 0;
  font-size: 12px;
}
.exit-history > .exit-status {
  border-top: 1px solid #e7ecee;
}
</style>
