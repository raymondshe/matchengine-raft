<template>
  <view class="adl-card">
    <view class="adl-head">
      <text>自动减仓优先级</text>
      <button class="chip" :disabled="busy" @click="read">{{busy?'正在查询':row?'刷新排名':'查看排名'}}</button>
    </view>
    <text v-if="error" class="down" role="alert">{{ error }}</text>
    <template v-if="row">
      <view class="adl-line">
        <view class="adl-meter" aria-hidden="true"><view v-for="n in 5" :key="n" :class="{lit:n<=row.level}"/></view>
        <text>{{row.eligible?'同向逐仓第 '+row.rank+' / '+row.total+' 位':'本仓当前未盈利'}}</text>
      </view>
      <text class="muted">标记价 {{row.mark}} USDT · {{chartDate(row.markMs,zone,'MM-DD HH:mm:ss')}} {{zoneOffsetLabel(row.markMs, zone)}}</text>
      <text class="muted">亮格越多，盈利仓位越优先被减仓。排名随行情和保证金变化。</text>
    </template>
  </view>
</template>
<script setup>
import {ref,watch,onBeforeUnmount} from 'vue'
import {request,token} from '../../services/platform.js'
import {validAdlRank} from '../../utils/liquidations.js'
import {zoneOffsetLabel, chartDate} from '../../utils/chart.js'
const p=defineProps({contract:String,symbol:String,zone:String})
const row=ref(null),busy=ref(false),error=ref('')
let generation=0
function reset(){generation++;row.value=null;busy.value=false;error.value=''}
watch([token,()=>p.contract,()=>p.symbol],reset,{flush:'sync'})
onBeforeUnmount(reset)
async function read(){
  const g=++generation
  busy.value=true;error.value=''
  try {
    const result=await request('/positions/adl?symbol='+encodeURIComponent(p.symbol)+'&contract='+encodeURIComponent(p.contract))
    if(g!==generation)return
    if(!validAdlRank(result,p.contract,p.symbol))throw Error('减仓排名数据异常')
    row.value=result
  }catch(e){if(g===generation){row.value=null;error.value=e.message || '减仓排名暂时不可用'}}
  finally{if(g===generation)busy.value=false}
}
</script>
<style scoped>
.adl-card{display:grid;gap:6px;border-top:1px solid var(--line);padding:10px 0;margin-top:8px}
.adl-head,.adl-line,.adl-meter{display:flex;align-items:center;gap:8px}
.adl-head{justify-content:space-between}
.adl-meter{gap:3px}.adl-meter>view{height:9px;width:13px;background:#e5e8ec;border-radius:2px}
.adl-meter>view.lit{background:#ac6809}
</style>
