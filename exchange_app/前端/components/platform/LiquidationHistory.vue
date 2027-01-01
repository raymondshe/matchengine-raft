<template>
  <view class="risk-history">
    <text v-if="error" class="down small" role="alert">{{ error }}</text>
    <text v-else-if="!items.length" class="muted small">{{busy?'正在读取强平记录…':'暂无强平结算记录'}}</text>
    <view v-for="r in items" :key="r.id" class="list-row">
      <view><text class="strong">{{ r.symbol }} / USDT · {{ r.side==='long'?'多仓':'空仓' }}</text>
        <text class="small block">{{ adlRoles[r.adlRole] || liquidationRoutes[r.route] }} · {{ r.quantity }} {{ r.symbol }}</text>
        <text class="tiny muted">{{ when(r.atMs/1000) }}</text></view>
      <view class="align-r"><text class="numeric">{{ r.realized }} USDT</text>
        <button class="text-btn small" @click="livePage('liquidation',{order:r.id})">强平凭证</button></view>
    </view>
    <view class="row gap8"><button class="chip" :disabled="busy" @click="read">刷新记录</button>
      <button v-if="trail.length" class="chip" :disabled="busy" @click="back">上一页</button>
      <button v-if="next" class="chip" :disabled="busy" @click="forward">下一页</button></view>
  </view>
</template>
<script setup>
import {computed} from 'vue'
import {request,token,when,livePage} from '../../services/platform.js'
import {useChartVisibility} from '../chart/navigation.js'
import {useExitPages} from '../../services/exitPages.js'
import {adlRoles,validLiquidation,liquidationRoutes} from '../../utils/liquidations.js'
const p=defineProps({owner:String}),visible=useChartVisibility()
const path=computed(()=>visible.value && p.owner?'/positions/liquidations':'')
const {items,error,busy,trail,next,read,back,forward}=useExitPages(path,{token,request,revision:computed(()=>p.owner),
  interval:5000,validate:r=>r.owner===p.owner && r.scope==='mine' && r.items.every(validLiquidation)})
</script>
<style scoped>.risk-history{display:grid;gap:12px;margin-top:12px}</style>
