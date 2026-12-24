<template>
  <view class="stack clearing-detail">
    <view class="panel pad" v-if="run">
      <view class="section-head"><text class="h3">{{ symbol }} / USDT</text><text class="small">{{ clearingStages[run.stage] }}</text></view>
      <text class="small muted block">合约结算批次 #{{ run.id }}</text>
      <view v-for="line in lines" :key="line[0]" class="row-between clearing-line">
        <text class="muted">{{ line[0] }}</text><text class="numeric">{{ line[1] }}</text>
      </view>
      <DualPrice v-if="run.markSource===dualSource && run.sampleMs" :symbol="run.symbol" :at="run.sampleMs" :mark="run.mark" :index="run.indexPrice" />
      <text v-if="run.stage!=='done'" class="small muted block">本合约的新交易请求等待结算，其他交易对可继续下单。</text>
    </view>
    <view v-if="error || !run" class="panel pad">
      <text :class="error?'down':'muted'" role="status">{{ error || '正在读取结算记录…' }}</text>
      <button v-if="error" class="chip" @click="read">重试</button>
    </view>
    <view v-if="point" class="panel pad">
      <ChartPanel :key="run.id" :symbol="point.symbol" venue="perp" :initial-reference="point" @zone-change="zone=$event"/>
    </view>
  </view>
</template>
<script setup>
import DualPrice from './DualPrice.vue'
import {dualSource} from '../../../shared/security/dual-reference.js'
import {computed, onUnmounted, ref, watch} from 'vue'
import ChartPanel from '../ChartPanel.vue'
import {useChartVisibility} from '../chart/navigation.js'
import {request} from '../../services/platform.js'
import {chartClockLabel, chartPreferenceKey, preferredChartZone, zoneName} from '../../utils/chart.js'
import {clearingPoint, clearingStages, validClearing} from '../../utils/liquidations.js'
const p=defineProps({symbol:String,id:String}),visible=useChartVisibility()
const run=ref(null),error=ref(''),zone=ref(preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
let version=0,timer
const point=computed(()=>clearingPoint(run.value))
const stamp=ms=>chartClockLabel(ms,zone.value,'YYYY-MM-DD HH:mm:ss.SSS')+' '+zoneName(zone.value)
const lines=computed(()=>{
  const r=run.value
  if(!r)return []
  const values=[['触发标记价',r.mark+' USDT'],...(r.markSource==='bitget-usdt-futures'?[['采样来源','Bitget 永续 · 隔离联调']]:[]),...(r.indexPrice?[['采样指数价',r.indexPrice+' USDT']]:r.markSource==='legacy-spot'?[['采样来源','历史现货参考']]:[]),['标记采样',stamp(r.sampleMs)],['开始结算',stamp(r.startedMs)],
    ['已提交批次',r.slices],['已复核仓位次数',r.checkedLots],['盘口强平成交',r.bookFills+' 笔']]
  if(r.finishedMs!==null)values.push(['完成结算',stamp(r.finishedMs)],['结算耗时',(r.finishedMs-r.startedMs)+' 毫秒'])
  if(r.waitingSamples)values.push(['后续待处理采样',r.waitingSamples+' 笔'])
  return values
})
async function read() {
  const current=++version
  clearTimeout(timer)
  if(!visible.value)return
  try {
    const data=await request('/market/risk-settlement?symbol='+encodeURIComponent(p.symbol)+'&id='+encodeURIComponent(p.id))
    if(current!==version)return
    if(!validClearing(data,p.symbol,p.id))throw Error('风控批次与当前选择不符')
    run.value=data
    error.value=''
    if(data.stage!=='done')timer=setTimeout(read,900)
  } catch(e) {if(current===version)error.value=e.message}
}
watch([visible,()=>p.symbol,()=>p.id],()=>{version++;clearTimeout(timer);run.value=null;error.value='';if(visible.value)read()},{immediate:true})
onUnmounted(()=>{version++;clearTimeout(timer)})
</script>
<style scoped>.clearing-line{gap:12px;padding:6px 0;font-size:13px}.clearing-line .numeric{text-align:right;overflow-wrap:anywhere}</style>
