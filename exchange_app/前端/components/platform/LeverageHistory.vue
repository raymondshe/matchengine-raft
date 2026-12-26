<template>
  <view class="lever-history">
    <view class="row-between">
      <text class="strong">持仓杠杆调整</text>
      <button class="text-btn" @click="livePage('leverageBatch',{mode:'history',order:contract||''})">批次记录</button>
      <button class="text-btn" :disabled="busy" @click="read">刷新记录</button>
    </view>
    <text v-if="error" class="small down block" role="alert">{{error}}</text>
    <view v-for="r in items" :key="r.id" class="lever-row">
      <view class="row-between">
        <text class="strong">{{r.symbol}} · {{r.side==='long'?'多仓':'空仓'}}　{{r.previous}}× → {{r.target}}×</text>
        <button class="text-btn small lever-help" @click="contactReceipt({type:'position_leverage',id:r.id})">咨询客服</button>
      </view>
      <text class="small block">保证金 {{r.marginBefore}} → {{r.marginAfter}} USDT</text>
      <text class="tiny muted block">本方强平触发价 {{r.triggerBefore || '—'}} → {{r.triggerAfter || '—'}}</text>
      <text class="tiny muted block">{{when(r.created)}} · 标记价 {{r.mark}}{{r.movement?' · 流水 #'+r.movement:' · 未动用余额'}}</text>
      <text v-if="!contract" class="tiny muted block" selectable>仓位 {{r.contract}}</text>
    </view>
    <text v-if="!items.length && !busy && !error" class="small muted">暂无杠杆调整记录</text>
    <view v-if="trail.length || next" class="row-between">
      <button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button>
      <text class="tiny muted">第 {{trail.length+1}} 页</text>
      <button class="chip" :disabled="busy || !next" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import {computed} from 'vue'
import {request,token,when,contactReceipt,livePage} from '../../services/platform.js'
import {leverageReceipt} from '../../utils/positionLeverage.js'
import {useExitPages} from '../../services/exitPages.js'
import {useChartVisibility} from '../chart/navigation.js'
const p=defineProps({owner:String,contract:String,revision:Number})
const visible=useChartVisibility()
const scope=computed(()=>visible.value && p.owner?'/positions/leverage/history'+(p.contract?'?contract='+encodeURIComponent(p.contract):''):'')
const {items,trail,next,error,busy,forward,back,read}=useExitPages(scope,{
  token,request,revision:computed(()=>p.revision),
  validate:page=>page.owner===p.owner && page.items.every(r=>leverageReceipt(r,p.owner,p.contract))
})
</script>
<style scoped>
.lever-history{display:grid;gap:8px;margin-top:14px;min-width:0}
.lever-row{border-top:1px solid #eef0f2;padding:10px 0;overflow-wrap:anywhere;line-height:1.65}
</style>
