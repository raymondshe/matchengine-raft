<template>
  <view class="order-capacity">
    <view class="row-between"><text class="strong">活动委托名额</text><button v-if="owner" class="text-btn" :disabled="busy" @click="read">刷新名额</button></view>
    <text class="small muted block">{{ symbol }} / USDT · {{ wallet==='futures'?'合约':wallet==='spot'?'现货':'逐仓杠杆' }} · 规则第 {{ effective.revision }} 版</text>
    <view class="capacity-grid">
      <view v-for="k in dimensions" :key="k">
        <text class="tiny muted block">{{ quotaLabels[k] }}</text>
        <text class="strong numeric">{{ page ? page.used[k]+' / ' : '' }}{{ effective.maximum[k] }}</text>
        <text v-if="page" class="tiny muted block">可用 {{ page.available[k] }}</text>
      </view>
    </view>
    <text v-if="error" class="small down block" role="status">{{ error }}</text>
    <text class="tiny muted block">{{ wallet==='futures'?'未触发开仓、止盈、止损及跟踪止损占用条件名额。市价和即时只减仓平仓无需新增挂单名额。':'限价主单附带两侧条件时共占三个活动名额和一个组合名额。部分成交的挂单继续占用，成交完毕或撤销后释放。' }}</text>
  </view>
</template>
<script setup>
import {ref,shallowRef,computed,watch,onScopeDispose} from 'vue'
import {request,token} from '../../services/platform.js'
import {useChartVisibility} from '../chart/navigation.js'
import {quotaLabels,quotaPath,readQuotaPage} from '../../utils/orderLimits.js'
const p=defineProps({owner:String,wallet:String,symbol:String,rule:Object})
const page=shallowRef(null),error=ref(''),busy=ref(false),visible=useChartVisibility()
const effective=computed(()=>page.value?.rule||p.rule),dimensions=computed(()=>p.wallet==='futures'?['orders','algo']:Object.keys(quotaLabels))
let generation=0,timer
async function read(){
  const v=++generation;clearTimeout(timer)
  if(!visible.value || !p.owner || !token.value){page.value=null;busy.value=false;return}
  busy.value=true;error.value=''
  try{
    const r=await request(quotaPath(p.wallet,p.symbol))
    if(v===generation)page.value=readQuotaPage(r,p.owner,p.wallet,p.symbol)
  }catch(e){if(v===generation){page.value=null;error.value=e.message}}
  finally{if(v===generation){busy.value=false;timer=setTimeout(read,5000)}}
}
watch([()=>p.owner,()=>p.wallet,()=>p.symbol,()=>p.rule.revision,token,visible],()=>{page.value=null;error.value='';read()},{immediate:true,flush:'sync'})
onScopeDispose(()=>{generation++;clearTimeout(timer)})
</script>
<style scoped>
.order-capacity { display:grid; gap:7px; }
.capacity-grid { display:grid; grid-template-columns:repeat(auto-fit,minmax(74px,1fr)); gap:10px; padding:10px 0; border-block:1px solid var(--line); }
</style>
