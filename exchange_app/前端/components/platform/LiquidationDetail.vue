<template>
  <view v-if="row" class="stack risk-receipt">
    <view class="panel pad">
      <view class="section-head"><text class="h3">{{ row.symbol }} / USDT · {{ row.side==='long'?'多仓':'空仓' }}</text>
        <text class="small">{{ adlRoles[row.adlRole] || (row.side===row.affectedSide?'本方触发强平':'对手方触发强平') }}</text></view>
      <text class="tiny muted block">{{ row.adlRole==='carried'?'计入接续仓位保证金的盈亏':'本次结算盈亏' }} · USDT</text>
      <text class="pnl numeric" :class="row.realized.startsWith('-')?'down':'up'">{{ row.realized }}</text>
      <view v-for="line in lines" :key="line[0]" class="row-between receipt-line">
        <text class="muted">{{ line[0] }}</text><text class="numeric">{{ line[1] }}</text></view>
      <DualPrice v-if="row.markSource===dualSource && row.markMs" :symbol="row.symbol" :at="row.markMs" :mark="row.mark" :index="row.indexPrice" />
      <view class="receipt-actions">
        <InsuranceFund :symbol="row.symbol"/>
        <button v-if="row.route==='adl'" class="text-btn" @click="openPositions">查看当前合约持仓</button>
        <button v-if="row.clearingId" class="text-btn" @click="livePage('riskClearing',{symbol:row.symbol,order:row.clearingId})">结算批次 #{{ row.clearingId }}</button>
        <button class="text-btn" @click="contactReceipt({type:'liquidation',id:row.id})">咨询这笔强平</button>
      </view>
      <text class="tiny muted block" selectable>原仓位 {{ row.origin }}</text>
    </view>
    <view v-if="row.markMs" class="panel pad"><view class="tabs">
      <button class="tab" :class="{on:kind==='mark'}" @click="kind='mark'">触发标记价</button>
      <button v-if="row.route==='book'" class="tab" :class="{on:kind==='fill'}" @click="kind='fill'">盘口成交价</button>
      <button v-if="row.route==='adl'" class="tab" :class="{on:kind==='adl'}" @click="kind='adl'">减仓结算价</button>
    </view><ChartPanel v-if="point" :key="row.id+kind" :symbol="point.symbol" venue="perp" :initial-reference="point" @zone-change="zone=$event"/></view>
  </view>
  <view v-else class="panel pad"><text class="small">{{ error || (busy?'正在核对强平凭证…':'当前账户无此强平凭证') }}</text>
    <button class="text-btn" @click="read">刷新</button></view>
</template>
<script setup>
import DualPrice from './DualPrice.vue'
import {dualSource} from '../../../shared/security/dual-reference.js'
import {computed,ref} from 'vue'
import {queryPath} from '../../utils/navigation.js'
import ChartPanel from '../ChartPanel.vue'
import InsuranceFund from './InsuranceFund.vue'
import {useChartVisibility} from '../chart/navigation.js'
import {request,token,contactReceipt,livePage} from '../../services/platform.js'
import {useExitPages} from '../../services/exitPages.js'
import {zoneOffsetLabel, chartDate,chartPreferenceKey,preferredChartZone} from '../../utils/chart.js'
import {adlRoles,liquidationPoint,liquidationRoutes,validLiquidation} from '../../utils/liquidations.js'
const p=defineProps({id:String,owner:String}),visible=useChartVisibility(),kind=ref('mark')
const zone=ref(preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
const path=computed(()=>visible.value&&p.owner&&p.id?'/positions/liquidations?id='+encodeURIComponent(p.id):'')
const {items,busy,error,read}=useExitPages(path,{token,request,revision:computed(()=>p.owner),
  validate:r=>r.owner===p.owner && r.scope==='mine' && r.items.every(i=>i.id===p.id && validLiquidation(i))})
const row=computed(()=>items.value[0]),point=computed(()=>liquidationPoint(row.value,kind.value))
function openPositions(){
  if(row.value)uni.navigateTo({url:queryPath('main/main',{tab:'futures',symbol:row.value.symbol+'USDT'})})
}
const stamp=ms=>chartDate(ms,zone.value,'YYYY-MM-DD HH:mm:ss.SSS')+(' ' + zoneOffsetLabel(ms, zone.value))
const lines=computed(()=>{
  const r=row.value
  if(!r)return []
  return [['结算方式',liquidationRoutes[r.route]],['结算数量',r.quantity+' '+r.symbol],['开仓价',r.entry],
    ['强平标记价',r.mark],...(r.markSource==='bitget-usdt-futures'?[['采样来源','Bitget 永续 · 隔离联调']]:[]),...(r.indexPrice?[['采样指数价',r.indexPrice+' USDT']]:r.markSource==='legacy-spot'?[['采样来源','历史现货参考']]:[]),['实际结算价',r.exit],['保证金结算盈亏',r.marginPnl+' USDT'],
    ['本人基金到账',r.myCredit+' USDT'],['本笔穿仓差额',r.gap+' USDT'],['基金已赔付',r.covered+' USDT'],
    ...(r.route==='adl'?[['自动减仓抵减',r.adlAbsorbed+' USDT'],['减仓方较标记价少实现的盈亏',r.profitDifference+' USDT']]:[]),
    ...(r.adlCancelledOrders?[['本次减仓撤单',r.adlCancelledOrders+' 笔'],['撤回委托返还',r.adlReleased+' USDT']]:[]),
    ...(r.adlCancelledPlans?[['撤回条件单',r.adlCancelledPlans+' 笔']]:[]),
    ...(r.adlOrdersPending?[['同合约委托','正在撤回']]:[]),
    ...(r.carriedContract?[['接续仓位',r.carriedContract]]:[]),
    ['未覆盖差额',r.uncovered+' USDT'],...(r.cancelledOpenOrders?[['本轮撤回开仓单',r.cancelledOpenOrders+' 笔'],['撤单返还保证金',r.releasedOrderMargin+' USDT']]:[]),...(r.markMs?[['标记采样',stamp(r.markMs)]]:[]),
    ...(r.fillMs?[['盘口成交',stamp(r.fillMs)],['成交序号','#'+r.fillSeq]]:[]),['结算时间',stamp(r.atMs)]]
})
</script>
<style scoped>
.pnl{display:block;font-size:27px;font-weight:650;margin:6px 0 14px}
.receipt-line{font-size:13px;padding:5px 0;gap:12px}
.receipt-line .numeric{text-align:right;overflow-wrap:anywhere}
.receipt-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:10px}
.receipt-actions > :deep(.text-btn){min-height:40px;padding:6px 12px;border:1px solid var(--line);border-radius:8px}
.risk-receipt .tiny[selectable]{margin-top:12px;overflow-wrap:anywhere}
</style>
